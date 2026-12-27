//! Which endings are listed, and what a request that is not costs.

use routectl_core::{ChatRequest, RequestObservation};
use routectl_usage::{CHANNEL_CAPACITY, Outcome, UsageWriter};

use super::*;
use crate::alloc_probe::count_allocs;
use crate::handlers::usage_capture::UsageCapture;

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

/// What one capture allocates from `for_request` to `finalize`, for a request
/// that carries `body` when it can be listed at all, and loses something when
/// `loses`.
fn capture_allocations(body: Option<&IngressWire>, loses: bool) -> u64 {
    let dir = crate::test_usage_dir::usage_dir();
    let (usage, _writer) = UsageWriter::start(dir.join("usage.db"), CHANNEL_CAPACITY, 0);
    let mut req = ChatRequest::default();
    req.routectl_internal.ingress_wire = body.cloned();
    let record = UsageRecord {
        harness: Harness::ClaudeCode,
        ..UsageRecord::default()
    };
    let (unread, problems) = (Arc::default(), Arc::default());
    let (mut capture, started) = count_allocs(|| {
        UsageCapture::for_request(record, usage, String::new(), &mut req, unread, problems)
    });
    if loses {
        let slot = req.routectl_internal.observation.as_ref().expect("a slot");
        slot.note_translation_drop("lane", "class");
    }
    let ((), ended) = count_allocs(|| {
        capture.finalize(Outcome::Ok);
        drop(capture.take_report());
    });
    started + ended
}

#[test]
fn a_request_with_nothing_to_list_costs_no_allocation_and_lets_go_of_the_body() {
    let wire = wire(1024);
    // Whatever the process sets up once is set up here.
    capture_allocations(Some(&wire), false);

    let unlisted = capture_allocations(Some(&wire), false);

    assert_eq!(unlisted, capture_allocations(None, false));
    assert!(wire.bytes.is_unique(), "nothing holds the body any more");
    let listed = capture_allocations(Some(&wire), true);
    assert!(
        listed > capture_allocations(None, true),
        "the count sees a listed one"
    );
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
