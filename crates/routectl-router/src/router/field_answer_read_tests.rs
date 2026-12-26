//! The one read behind a status surface's learned rows: which rows and values
//! it carries, what it locks, when it asks for the time, and that a row never
//! takes a value or a canary state of another lifecycle of its key.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};

use crate::field_canary::CanaryOutcome;
use crate::field_verdict::FieldVerdictKey;
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::{LearnKey, NegativeEvidence, PurgePreparation};
use crate::router::{AnsweredCapabilities, RefusalAnswer, RequestEdit, Router};

const KIND: &str = "openai-compat";
const LANE: &str = "alpha#model-x";
const BASE: &str = "https://alpha.example.test/v1";
const LIMITED: &str = "max_tokens";
const DROPPED: &str = "temperature";

const FIRST_LIMIT: VerdictValue = VerdictValue::Ceiling(8192);
const LATER_LIMIT: VerdictValue = VerdictValue::Ceiling(16_384);

fn router() -> Router {
    let config = format!(
        "[providers.alpha]\nformat = \"openai-chat\"\nbase_url = \"{BASE}\"\n\
         credential = \"literal:k\"\nauth = \"bearer\"\n"
    );
    Router::new(Arc::new(toml::from_str(&config).expect("valid test toml")))
        .with_capability_writes_assumed_durable_for_tests()
}

fn verdict_key(path: &str) -> FieldVerdictKey {
    FieldVerdictKey::from_capability_key(
        crate::state_key::StateKey::parse(LANE).expect("a lane"),
        crate::field_capability::field_capability_key(path).expect("a qualified path"),
        KIND.to_string(),
    )
}

/// One lifecycle of a refusal: the value it was learned with, and whether a
/// canary disproved it after its confirmation.
#[derive(Clone, Copy)]
struct Learned {
    value: Option<VerdictValue>,
    is_suspended: bool,
}

impl Learned {
    const fn confirmed(value: Option<VerdictValue>) -> Self {
        Self {
            value,
            is_suspended: false,
        }
    }

    const fn suspended(value: Option<VerdictValue>) -> Self {
        Self {
            value,
            is_suspended: true,
        }
    }
}

fn learn(router: &Router, path: &str, learned: Learned) {
    let key = verdict_key(path);
    let verdicts = router.field_verdicts();
    let now = Instant::now();
    let event = verdicts
        .admit_provisional(&key, BASE, router.registry_generation(), now)
        .admitted()
        .expect("nothing is resident for the field")
        .commit(SignalTier::SelfIdentifying, learned.value, 400, vec![], now)
        .expect("the refusal is learned");
    let canaries = verdicts.canaries();
    assert!(
        canaries
            .acknowledge_confirmation(&key, event.incarnation, 1)
            .accepted
    );
    if learned.is_suspended {
        canaries
            .claim_due_canary(&key, event.incarnation)
            .expect("the canary is claimed")
            .settle(CanaryOutcome::Regressed);
    }
}

fn clear(router: &Router, path: &str) {
    router
        .field_verdicts()
        .clear_accepted(
            &verdict_key(path),
            router.learned_registry().current_admission_for_tests(),
        )
        .expect("the refusal was resident");
}

fn read(router: &Router) -> AnsweredCapabilities {
    router.answered_capability_snapshot(Instant::now)
}

/// The value and the answer of the one resident row.
fn only_row(read: &AnsweredCapabilities) -> (Option<VerdictValue>, Option<RefusalAnswer>) {
    let [entry] = read.entries.as_slice() else {
        panic!("one row: {:?}", read.entries);
    };
    (
        entry.value,
        read.answers.get(&entry.state_key, &entry.feature_key),
    )
}

const CHANGED: Option<RefusalAnswer> = Some(RefusalAnswer::Adjust(Some(RequestEdit::Changed)));
const REMOVED: Option<RefusalAnswer> = Some(RefusalAnswer::Adjust(Some(RequestEdit::Removed)));
const MOVED: Option<RefusalAnswer> = Some(RefusalAnswer::MoveTarget);

/// A refusal cleared and learned again after the rows were read leaves the
/// read row without a value and unconfirmed: it takes neither from the later
/// lifecycle. The reads before and after show each lifecycle whole.
///
/// Mutation checks: answer the latest stored value whatever its incarnation ->
/// red on the limit rows; answer the resident canary state and its
/// confirmations whatever its incarnation -> red on the dropped field.
#[test]
fn a_row_never_takes_the_value_or_canary_state_of_a_later_lifecycle() {
    // (name, field, first lifecycle, its row, second lifecycle, its row)
    let cases = [
        (
            "another limit",
            LIMITED,
            Learned::confirmed(Some(FIRST_LIMIT)),
            (Some(FIRST_LIMIT), CHANGED),
            Learned::confirmed(Some(LATER_LIMIT)),
            (Some(LATER_LIMIT), CHANGED),
        ),
        (
            "another limit, only the later one suspended",
            LIMITED,
            Learned::confirmed(Some(FIRST_LIMIT)),
            (Some(FIRST_LIMIT), CHANGED),
            Learned::suspended(Some(LATER_LIMIT)),
            (Some(LATER_LIMIT), MOVED),
        ),
        (
            "a dropped field, only the earlier one suspended",
            DROPPED,
            Learned::suspended(None),
            (None, MOVED),
            Learned::confirmed(None),
            (None, REMOVED),
        ),
    ];
    let mut got = Vec::new();
    let mut want = Vec::new();
    for (name, path, first, first_row, second, second_row) in cases {
        // Arrange
        let router = Arc::new(router());
        learn(&router, path, first);
        assert_eq!(only_row(&read(&router)), first_row, "premise: {name}");
        let relearning = Arc::clone(&router);
        router
            .field_verdicts()
            .set_state_read_pause_hook(Box::new(move || {
                clear(&relearning, path);
                learn(&relearning, path, second);
            }));

        // Act
        let raced = read(&router);

        got.push((name, only_row(&raced), only_row(&read(&router))));
        want.push((name, (None, MOVED), second_row));
    }

    // Assert
    assert_eq!(got, want);
}

/// The registry locks one read takes and its clock, in order, then how often it
/// reads the canary states and the values.
fn locks_of_one_read(refusals: usize) -> (Vec<&'static str>, usize, usize) {
    let router = router();
    for idx in 0..refusals {
        learn(
            &router,
            &format!("thinking.enabled.display{idx}"),
            Learned::confirmed(None),
        );
    }
    let taken = Arc::new(Mutex::new(Vec::new()));
    let (by_lock, by_clock) = (Arc::clone(&taken), Arc::clone(&taken));
    router
        .learned_registry()
        .set_lock_acquire_hook(Box::new(move |lock| by_lock.lock().push(lock)));
    let verdicts = router.field_verdicts();
    let before = (verdicts.canaries().state_reads(), verdicts.value_reads());

    let read = router.answered_capability_snapshot(|| {
        by_clock.lock().push("clock");
        Instant::now()
    });

    assert_eq!(read.entries.len(), refusals, "premise: every row was read");
    assert!(
        read.entries.iter().all(|entry| read
            .answers
            .get(&entry.state_key, &entry.feature_key)
            .is_some()),
        "premise: every row was answered",
    );
    let taken = taken.lock().clone();
    (
        taken,
        verdicts.canaries().state_reads() - before.0,
        verdicts.value_reads() - before.1,
    )
}

/// However many refusals are resident, one read takes the registry's two locks
/// once each, shared and in their documented order, and each store once. The
/// clock runs under them, so no row was first or last seen after it.
///
/// Mutation checks: read a store once per row -> red at 64; take the clock
/// before the rows -> red.
#[test]
fn one_read_takes_each_lock_once_however_many_refusals_are_resident() {
    let expected = (vec!["entries.shared", "purge_leases.shared", "clock"], 1, 1);

    assert_eq!([1, 64].map(locks_of_one_read), [expected.clone(), expected]);
}

/// The read carries the rows and values the plain snapshot does: this config's
/// kind only, and a value only where the repair writes one.
///
/// Mutation checks: skip the kind selection -> red on the row count; attach the
/// stored value to every field row -> red on the dropped field.
#[test]
fn the_read_carries_the_rows_and_values_of_the_plain_snapshot() {
    // Arrange
    let router = router();
    learn(&router, LIMITED, Learned::confirmed(Some(FIRST_LIMIT)));
    learn(&router, DROPPED, Learned::confirmed(Some(FIRST_LIMIT)));
    for (key, kind) in [("web_search", KIND), ("computer_use", "anthropic-api")] {
        router.learned_registry().observe_any_key_for_tests(
            LearnKey {
                state_key: LANE,
                feature_key_raw: key,
                provider_kind: kind,
            },
            NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            Instant::now(),
        );
    }

    // Act
    let entries = read(&router).entries;

    // Assert
    assert_eq!(entries, router.learned_capability_snapshot());
    let mut values: Vec<_> = entries.iter().map(|entry| entry.value).collect();
    values.sort_by_key(Option::is_some);
    assert_eq!(values, vec![None, None, Some(FIRST_LIMIT)]);
}

/// Only a refusal dispatch would act on is answered from its confirmation: a
/// lapsed one and one a purge has captured move the target.
///
/// Mutation checks: drop the lease or the acting predicate -> red on that row.
#[test]
fn a_lapsed_or_captured_refusal_is_not_answered_as_repaired() {
    type Arrange = fn(&Router, &FieldVerdictKey);
    let cases: [(&str, Arrange, Option<RefusalAnswer>); 3] = [
        ("acting", |_, _| {}, CHANGED),
        (
            "lapsed",
            |router, key| {
                assert!(router.learned_registry().expire_keyed(
                    LANE,
                    key.capability_key(),
                    KIND,
                    Instant::now(),
                ));
            },
            MOVED,
        ),
        (
            "captured by a purge",
            |router, key| {
                let prepared = router.learned_registry().prepare_purge(
                    router.registry_generation(),
                    LANE,
                    key.capability_key(),
                    KIND,
                );
                assert!(matches!(prepared, PurgePreparation::Reserved(_)));
                // The lease must outlive the read below.
                std::mem::forget(prepared);
            },
            MOVED,
        ),
    ];
    for (name, arrange, answer) in cases {
        let router = router();
        learn(&router, LIMITED, Learned::confirmed(Some(FIRST_LIMIT)));
        arrange(&router, &verdict_key(LIMITED));

        assert_eq!(
            only_row(&read(&router)),
            (Some(FIRST_LIMIT), answer),
            "{name}"
        );
    }
}
