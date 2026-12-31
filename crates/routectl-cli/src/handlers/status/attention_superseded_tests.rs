//! A model that fails to load for a new cause is listed under that cause
//! alone: the item of its former cause is neither kept nor shown recovered,
//! because the model never loaded. An item over several models read back from
//! the memory words the verdict as a new one does.

use routectl_core::failure_class::LastOutcome;
use routectl_router::{LoadFailureCause, ModelLoadFailure};

use super::tests::{MIN, START, at};
use super::*;
use crate::commands::doctor::SeatFix;
use crate::commands::doctor::attention::{LoadFailureSnapshot, RouteSnapshot};

/// A model, its provider entry and why it did not load.
type Failed = (&'static str, &'static str, LoadFailureCause);

/// A listed item: its key, state, start and recovery.
type Listed = (String, ItemState, Option<i64>, Option<i64>);

const DAMAGED: LoadFailureCause = LoadFailureCause::LoginsUnreadable;
const OTHER: LoadFailureCause = LoadFailureCause::Other;
const SECRET: LoadFailureCause = LoadFailureCause::SecretFileUnreadable;

const A_DAMAGED: &str = "model_not_loaded:entry-a/logins_unreadable";
const A_OTHER: &str = "model_not_loaded:entry-a/other";
const A_SECRET: &str = "model_not_loaded:entry-a/secret_file_unreadable";
const B_DAMAGED: &str = "model_not_loaded:entry-b/logins_unreadable";

fn with_failures(now_ms: i64, failed: &[Failed]) -> AttentionInputs {
    let load_failures = failed
        .iter()
        .map(|(model, entry, cause)| LoadFailureSnapshot {
            failure: ModelLoadFailure {
                model: (*model).to_string(),
                provider_entry: (*entry).to_string(),
                cause: cause.clone(),
            },
            account: None,
            entry_fix: SeatFix::Credential {
                entry: (*entry).to_string(),
                scheme: None,
            },
            unreadable_file: None,
        })
        .collect();
    AttentionInputs {
        load_failures,
        ..at(now_ms)
    }
}

fn listed(attention: &Attention) -> Vec<Listed> {
    let mut items: Vec<Listed> = attention
        .items
        .iter()
        .map(|item| {
            (
                item.key.clone(),
                item.state,
                item.since_ms,
                item.recovered_at_ms,
            )
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    items
}

/// The start of read number `index`; reads are a minute apart.
const fn read_at(index: i64) -> i64 {
    START + index * MIN
}

fn active(key: &str, since: i64) -> Listed {
    (
        key.to_string(),
        ItemState::Active,
        Some(read_at(since)),
        None,
    )
}

fn recovered(key: &str, since: i64, cleared: i64) -> Listed {
    (
        key.to_string(),
        ItemState::Recovered,
        Some(read_at(since)),
        Some(read_at(cleared)),
    )
}

struct Case {
    name: &'static str,
    /// What each read saw, a minute apart.
    reads: Vec<Vec<Failed>>,
    /// The list of the last read, by key.
    expected: Vec<Listed>,
}

fn superseded_cases() -> Vec<Case> {
    vec![
        Case {
            name: "the cause changes",
            reads: vec![
                vec![("m", "entry-a", DAMAGED)],
                vec![("m", "entry-a", OTHER)],
            ],
            expected: vec![active(A_OTHER, 1)],
        },
        Case {
            name: "the cause changes and changes back",
            reads: vec![
                vec![("m", "entry-a", DAMAGED)],
                vec![("m", "entry-a", OTHER)],
                vec![("m", "entry-a", DAMAGED)],
            ],
            expected: vec![active(A_DAMAGED, 2)],
        },
        Case {
            name: "the cause changes, then the model loads",
            reads: vec![
                vec![("m", "entry-a", DAMAGED)],
                vec![("m", "entry-a", OTHER)],
                vec![],
            ],
            expected: vec![recovered(A_OTHER, 1, 2)],
        },
        Case {
            name: "the model loads, then fails for another cause",
            reads: vec![
                vec![("m", "entry-a", DAMAGED)],
                vec![],
                vec![("m", "entry-a", OTHER)],
            ],
            expected: vec![active(A_OTHER, 2)],
        },
        Case {
            name: "two of three models load and one fails for a new cause",
            reads: vec![
                vec![
                    ("m1", "entry-a", DAMAGED),
                    ("m2", "entry-a", DAMAGED),
                    ("m3", "entry-a", DAMAGED),
                ],
                vec![("m3", "entry-a", OTHER)],
            ],
            expected: vec![active(A_OTHER, 1)],
        },
        Case {
            name: "the model fails under another provider entry",
            reads: vec![
                vec![("m", "entry-a", DAMAGED)],
                vec![("m", "entry-b", DAMAGED)],
            ],
            expected: vec![active(B_DAMAGED, 1)],
        },
    ]
}

/// Items whose models all loaded stay recoveries, whatever else fails.
fn recovered_cases() -> Vec<Case> {
    vec![
        Case {
            name: "one entry changes cause while the other loads",
            reads: vec![
                vec![("m-a", "entry-a", DAMAGED), ("m-b", "entry-b", DAMAGED)],
                vec![("m-a", "entry-a", OTHER)],
            ],
            expected: vec![active(A_OTHER, 1), recovered(B_DAMAGED, 0, 1)],
        },
        Case {
            name: "another model of the entry fails for a new cause",
            reads: vec![
                vec![("m1", "entry-a", DAMAGED)],
                vec![("m2", "entry-a", OTHER)],
            ],
            expected: vec![recovered(A_DAMAGED, 0, 1), active(A_OTHER, 1)],
        },
        Case {
            name: "one of two causes on an entry clears",
            reads: vec![
                vec![("m1", "entry-a", OTHER), ("m2", "entry-a", SECRET)],
                vec![("m1", "entry-a", OTHER)],
            ],
            expected: vec![active(A_OTHER, 0), recovered(A_SECRET, 0, 1)],
        },
    ]
}

fn assert_last_read(cases: Vec<Case>) {
    for case in cases {
        let memory = AttentionMemory::new();

        let mut last = Vec::new();
        for (index, failed) in (0..).zip(&case.reads) {
            let inputs = with_failures(read_at(index), failed);
            last = listed(&memory.build(inputs, DoctorCoverage::Current));
        }

        assert_eq!(last, case.expected, "{}", case.name);
        assert_eq!(memory.stored_len(), case.expected.len(), "{}", case.name);
    }
}

#[test]
fn an_item_is_forgotten_while_one_of_its_models_fails_under_another() {
    assert_last_read(superseded_cases());
}

#[test]
fn an_item_none_of_whose_models_still_fails_is_recovered() {
    assert_last_read(recovered_cases());
}

/// The routes `m` and `m2` of one entry with open circuits: one
/// `provider_failing` item, naming both.
fn with_open_routes(now_ms: i64) -> AttentionInputs {
    let open = |route: &str| RouteSnapshot {
        state_key: route.to_string(),
        provider_entry: "entry-a".to_string(),
        account: None,
        last_outcome: Some(LastOutcome::Http5xx),
        circuit_open: true,
        retrying: false,
        open_since_ms: Some(START),
    };
    AttentionInputs {
        routes: vec![open("m"), open("m2")],
        ..at(now_ms)
    }
}

/// An item of another kind can name the same model by its route. Neither
/// supersedes the other, whichever is listed first.
#[test]
fn an_item_of_another_kind_naming_the_model_changes_no_recovery() {
    let failed = |now_ms| with_failures(now_ms, &[("m", "entry-a", OTHER)]);
    let routes_key = "provider_failing:entry-a/http_5xx";
    let rows = [
        (
            "the routes fail, then the model does not load",
            [with_open_routes(read_at(0)), failed(read_at(1))],
            [active(A_OTHER, 1), recovered(routes_key, 0, 1)],
        ),
        (
            "the model loads, then its route fails",
            [failed(read_at(0)), with_open_routes(read_at(1))],
            [
                recovered(A_OTHER, 0, 1),
                (routes_key.to_string(), ItemState::Active, Some(START), None),
            ],
        ),
    ];
    for (name, [first, second], expected) in rows {
        let memory = AttentionMemory::new();
        memory.build(first, DoctorCoverage::Current);

        let after = memory.build(second, DoctorCoverage::Current);

        assert_eq!(listed(&after), expected, "{name}");
    }
}

/// The older read sampled before the newer one and reaches the memory after
/// it. It neither forgets what the newer read recorded nor brings back what
/// the newer read superseded.
#[test]
fn an_older_read_neither_supersedes_nor_restores_an_item() {
    let rows: [(&str, Vec<Failed>, Vec<Failed>, Listed); 3] = [
        (
            "it saw the former cause",
            vec![("m", "entry-a", DAMAGED)],
            vec![("m", "entry-a", OTHER)],
            active(A_OTHER, 2),
        ),
        (
            "it saw a cause the newer read did not",
            vec![("m", "entry-a", OTHER)],
            vec![("m", "entry-a", DAMAGED)],
            active(A_DAMAGED, 0),
        ),
        (
            "it saw another cause before the model loaded",
            vec![("m", "entry-a", OTHER)],
            vec![],
            recovered(A_DAMAGED, 0, 2),
        ),
    ];
    for (name, older_saw, newer_saw, expected) in rows {
        // Arrange
        let memory = AttentionMemory::new();
        let doctor = || DoctorRead::Current(memory.gathered_now());
        let first = with_failures(read_at(0), &[("m", "entry-a", DAMAGED)]);
        memory.build(first, DoctorCoverage::Current);
        let (older, ()) = memory.sample_with(|| ());
        let (newer, ()) = memory.sample_with(|| ());
        let applied = memory.build_sampled(newer, with_failures(read_at(2), &newer_saw), doctor());
        let stored = memory.sample_state_debug();

        // Act
        let late = memory.build_sampled(older, with_failures(read_at(2), &older_saw), doctor());

        // Assert
        assert_eq!(listed(&applied), std::slice::from_ref(&expected), "{name}");
        assert_eq!(listed(&late), [expected], "{name}");
        assert_eq!(memory.sample_state_debug(), stored, "{name}");
    }
}

/// The item is new in the first read, stored again by the second, and read
/// back from the memory by a sample older than both that saw no failure.
#[test]
fn a_remembered_item_over_several_models_words_the_verdict_as_a_new_one() {
    let memory = AttentionMemory::new();
    let failed = [("a", "entry-a", OTHER), ("b", "entry-a", OTHER)];
    let doctor = || DoctorRead::Current(memory.gathered_now());
    let (older, ()) = memory.sample_with(|| ());

    let new = memory.build(with_failures(read_at(0), &failed), DoctorCoverage::Current);
    let again = memory.build(with_failures(read_at(1), &failed), DoctorCoverage::Current);
    let remembered = memory.build_sampled(older, with_failures(read_at(2), &[]), doctor());

    assert_eq!(
        new.verdict.text,
        "entry-a: 2 models failed to load (routectl's log says why)"
    );
    assert_eq!(again.verdict, new.verdict);
    assert_eq!(remembered.verdict, new.verdict);
}
