//! Which endings are listed, and what a request that is not costs.

use routectl_core::{ChatRequest, EligibilityReason, Error, RefusalReason, UpstreamReason};
use routectl_usage::{CHANNEL_CAPACITY, Outcome, UsageHandle, UsageWriter};

use super::*;
use crate::alloc_probe::count_allocs;
use crate::handlers::usage_capture::{UsageCapture, error_class_of};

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

/// The name of `error`'s variant. No arm stands for the rest, so a new variant
/// does not compile here until it has a name, and then a row in [`endings`].
const fn variant_of(error: &Error) -> &'static str {
    match error {
        Error::Upstream { .. } => "Upstream",
        Error::NormalizeRequest(..) => "NormalizeRequest",
        Error::NormalizeResponse(..) => "NormalizeResponse",
        Error::UnknownProvider(_) => "UnknownProvider",
        Error::UnknownAlias(_) => "UnknownAlias",
        Error::Auth(_) => "Auth",
        Error::Credential { .. } => "Credential",
        Error::Config(_) => "Config",
        Error::Internal(_) => "Internal",
        Error::Validation(..) => "Validation",
        Error::LocalRefusal { .. } => "LocalRefusal",
        Error::Streaming(_) => "Streaming",
        Error::NotImplemented(..) => "NotImplemented",
        Error::CapabilityUnsupportedEverywhere { .. } => "CapabilityUnsupportedEverywhere",
        Error::LocallyUnavailable { .. } => "LocallyUnavailable",
        Error::Io(_) => "Io",
        Error::Json(_) => "Json",
    }
}

/// The kinds listed with no note about the reply, a note of lost bytes, and
/// one of unreadable bytes.
type Listed = [&'static [ProblemKind]; 3];

const NEVER: Listed = [&[]; 3];
const ALWAYS: Listed = [&[ProblemKind::InternalError]; 3];
const UNREADABLE: &[ProblemKind] = &[ProblemKind::ReplyUnreadable];
const WHEN_UNREADABLE: Listed = [&[], &[], UNREADABLE];
const UNLESS_LOST: Listed = [UNREADABLE, &[], UNREADABLE];

/// Every variant of [`Error`], its class in the usage row and what is listed.
/// `Upstream` stands here twice: only its status 0 is no answer.
fn endings() -> Vec<(&'static str, Error, &'static str, Listed)> {
    let m = || "m".to_owned();
    let reason = RefusalReason::Unparseable;
    let local = Error::LocalRefusal {
        provider: m(),
        detail: m(),
        reason,
    };
    let credential = Error::Credential {
        detail: m(),
        reason: UpstreamReason::CredentialInvalid,
        parked_until_ms: None,
    };
    let unavailable = Error::LocallyUnavailable {
        reason: EligibilityReason::BreakerOpen,
        retry_after: None,
    };
    let unsupported = Error::capability_unsupported_everywhere("c", ["lane"]);
    let request = Error::normalize_request("p", "m", reason);
    let reply = Error::normalize_response("p", "m");
    let json = serde_json::from_str::<u8>("x").expect_err("no JSON");
    let refused = Error::upstream("p", 503, "m");
    let no_answer = Error::upstream("p", 0, "m");
    vec![
        ("Upstream", refused, "upstream", NEVER),
        ("Upstream", no_answer, "upstream", WHEN_UNREADABLE),
        ("NormalizeRequest", request, "normalize_request", NEVER),
        (
            "NormalizeResponse",
            reply,
            "normalize_response",
            UNLESS_LOST,
        ),
        (
            "UnknownProvider",
            Error::UnknownProvider(m()),
            "unknown_provider",
            NEVER,
        ),
        (
            "UnknownAlias",
            Error::UnknownAlias(m()),
            "unknown_alias",
            NEVER,
        ),
        ("Auth", Error::Auth(m()), "auth", NEVER),
        ("Credential", credential, "auth", NEVER),
        ("Config", Error::Config(m()), "config", NEVER),
        ("Internal", Error::Internal(m()), "internal", ALWAYS),
        (
            "Validation",
            Error::Validation(m(), reason),
            "validation",
            NEVER,
        ),
        ("LocalRefusal", local, "local_refusal", NEVER),
        (
            "Streaming",
            Error::streaming(m()),
            "streaming",
            WHEN_UNREADABLE,
        ),
        (
            "NotImplemented",
            Error::NotImplemented(m(), m()),
            "not_implemented",
            NEVER,
        ),
        (
            "CapabilityUnsupportedEverywhere",
            unsupported,
            "capability_unsupported",
            NEVER,
        ),
        (
            "LocallyUnavailable",
            unavailable,
            "locally_unavailable",
            NEVER,
        ),
        ("Io", Error::Io(std::io::Error::other("m")), "other", NEVER),
        ("Json", Error::Json(json), "other", NEVER),
    ]
}

/// What the capture of a request that ended in `error` lists.
fn listed(error: &Error, read: Option<ReplyReadFailure>, usage: &UsageHandle) -> Vec<ProblemKind> {
    let mut req = ChatRequest::default();
    req.routectl_internal.ingress_wire = Some(wire(8));
    let (record, usage) = (UsageRecord::default(), usage.clone());
    let (unread, problems) = (Arc::default(), Arc::default());
    let mut capture =
        UsageCapture::for_request(record, usage, String::new(), &mut req, unread, problems);
    if let Some(read) = read {
        let slot = req.routectl_internal.observation.as_ref().expect("a slot");
        slot.note_reply_read_failure(read);
    }
    capture.observe_error(error);
    capture.finalize(Outcome::UpstreamError);
    let found = capture
        .take_report()
        .map(|mut report| std::mem::take(&mut report.found));
    found
        .into_iter()
        .flatten()
        .map(|found| found.kind)
        .collect()
}

#[test]
fn every_error_has_one_class_and_what_is_listed_follows_it() {
    let dir = crate::test_usage_dir::usage_dir();
    let (usage, _writer) = UsageWriter::start(dir.join("usage.db"), CHANNEL_CAPACITY, 0);
    let notes = [
        None,
        Some(ReplyReadFailure::Interrupted),
        Some(ReplyReadFailure::Unreadable),
    ];
    for (variant, error, class, expected) in endings() {
        assert_eq!(variant_of(&error), variant);
        assert_eq!(error_class_of(&error), class, "{variant}");
        for (note, expected) in notes.into_iter().zip(expected) {
            assert_eq!(
                listed(&error, note, &usage),
                expected,
                "{error:?}, {note:?}"
            );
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
