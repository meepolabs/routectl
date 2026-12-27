//! Which endings are listed, and what a request that is not costs.

use routectl_core::RequestObservation;

use super::*;
use crate::alloc_probe::count_allocs;

fn wire(len: usize) -> IngressWire {
    let bytes = Bytes::from(vec![b' '; len]);
    // A handler holds the body too, so the bytes are shared already.
    drop(bytes.clone());
    IngressWire {
        bytes,
        dialect: IngressDialect::Chat,
        client_version: Some("2.1.341".into()),
    }
}

fn kinds(error: &Error, read: Option<ReplyReadFailure>) -> Vec<ProblemKind> {
    let slot = RequestObservation::new();
    if let Some(read) = read {
        slot.note_reply_read_failure(read);
    }
    let found = found_in(&slot.snapshot(), FinalFailure::of(error));
    found.into_iter().map(|found| found.kind).collect()
}

#[test]
fn a_final_error_is_listed_only_when_routectl_failed_or_could_not_read_the_reply() {
    let upstream = |status| Error::upstream("p", status, "m");
    let unreadable = [ProblemKind::ReplyUnreadable].as_slice();
    let refused = Error::normalize_response("p", "m");
    let rows: [(&str, Error, [&[ProblemKind]; 3]); 6] = [
        // With no note, a note of lost bytes, a note of unreadable ones.
        (
            "internal",
            Error::Internal("m".into()),
            [[ProblemKind::InternalError].as_slice(); 3],
        ),
        ("whole reply", refused, [unreadable, &[], unreadable]),
        (
            "stream",
            Error::Streaming("m".into()),
            [&[], &[], unreadable],
        ),
        ("no status", upstream(0), [&[], &[], unreadable]),
        ("refusal", upstream(503), [&[], &[], &[]]),
        ("config", Error::Config("m".into()), [&[], &[], &[]]),
    ];
    for (name, error, expected) in rows {
        let notes = [
            None,
            Some(ReplyReadFailure::Interrupted),
            Some(ReplyReadFailure::Unreadable),
        ];
        for (note, expected) in notes.into_iter().zip(expected) {
            assert_eq!(kinds(&error, note), expected, "{name}, {note:?}");
        }
    }
}

#[test]
fn a_request_with_nothing_to_list_allocates_nothing_and_lets_go_of_the_body() {
    let store = Arc::<ProblemStore>::default();
    let wire = wire(1024);
    let row = UsageRecord::default();
    let snapshot = RequestObservation::new().snapshot();

    let (report, allocations) = count_allocs(|| {
        let seed = ReportSeed::new(Arc::clone(&store), &wire, Harness::ClaudeCode);
        assert!(!wire.bytes.is_unique(), "the seed holds the body");
        seed.into_report(&row, &snapshot, None)
    });

    assert!(report.is_none());
    assert_eq!(allocations, 0);
    assert!(wire.bytes.is_unique(), "nothing holds the body any more");
}

#[test]
fn a_body_past_the_limit_is_never_held() {
    for (len, is_held) in [
        (MAX_OUTLINE_BODY_LEN, true),
        (MAX_OUTLINE_BODY_LEN + 1, false),
    ] {
        let wire = wire(len);

        let _seed = ReportSeed::new(Arc::default(), &wire, Harness::Other);

        assert_eq!(!wire.bytes.is_unique(), is_held, "{len}");
    }
}
