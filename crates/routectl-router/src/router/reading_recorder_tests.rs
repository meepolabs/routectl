//! Which readings reach the installed `ReadingRecorder`, and under which locks.

use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, SystemTime};

use parking_lot::Mutex;
use routectl_core::upstream_meta::{AnthropicUnifiedQuota, CodexQuota, UpstreamMeta};
use routectl_core::{ChatChunk, ChatResponse};

use super::super::Router;
use super::account_readings_tests::{ACCOUNT, anthropic_running, rfc3339_in, router};
use crate::ReadingRecorder;
use crate::quota::feed::{FirstChunkFeed, feed_response};
use crate::quota::freshness::ObservationStamp;
use crate::quota::key::{SeatKey, seat_key_for_served_identity};
use crate::quota::reading::ReadingSource;
use crate::quota::usage_body::UsageVendor;
use crate::quota::view::AcceptedReading;

#[derive(Default)]
struct Recorded {
    readings: Mutex<Vec<(String, AcceptedReading)>>,
    forgotten: Mutex<Vec<String>>,
}

impl ReadingRecorder for Recorded {
    fn record(&self, account: &str, reading: &AcceptedReading) {
        self.readings
            .lock()
            .push((account.to_owned(), reading.clone()));
    }

    fn forget(&self, account: &str) {
        self.forgotten.lock().push(account.to_owned());
    }
}

impl Recorded {
    /// `(account, source, used fraction of each window)` per reading.
    fn seen(&self) -> Vec<(String, ReadingSource, Vec<f64>)> {
        self.readings
            .lock()
            .iter()
            .map(|(account, reading)| {
                let used = reading.windows.iter().map(|w| w.used).collect();
                (account.clone(), reading.source, used)
            })
            .collect()
    }
}

fn recorded_router() -> (Router, Arc<Recorded>) {
    let recorded = Arc::new(Recorded::default());
    let recorder: Arc<dyn ReadingRecorder> = recorded.clone();
    (router().with_reading_recorder(recorder), recorded)
}

fn reset_secs() -> String {
    (SystemTime::now() + Duration::from_hours(1))
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("a post-epoch clock")
        .as_secs()
        .to_string()
}

fn anthropic(used: &str) -> UpstreamMeta {
    let mut quota = AnthropicUnifiedQuota::default();
    quota.utilization = Some(used.into());
    quota.extras = vec![("5h-reset".into(), reset_secs())];
    UpstreamMeta::from_anthropic_unified(quota)
}

fn codex(percent: &str) -> UpstreamMeta {
    let mut quota = CodexQuota::default();
    quota.primary_used_percent = Some(percent.into());
    quota.primary_reset_at = Some(reset_secs());
    quota.extras = vec![("primary-window-minutes".into(), "300".into())];
    UpstreamMeta::from_codex(quota)
}

fn seat(account: &str) -> SeatKey {
    seat_key_for_served_identity(account)
}

fn respond(router: &Router, account: &str, meta: UpstreamMeta) {
    let response = ChatResponse {
        upstream_meta: Some(meta),
        ..Default::default()
    };
    feed_response(&router.quota_store, Some(&seat(account)), &response);
}

fn poll(router: &Router, percent: u32) -> bool {
    let generation = router.acquire_credential_generation(ACCOUNT);
    let body = anthropic_running(percent, &rfc3339_in(Duration::from_hours(1)));
    router
        .observe_polled_usage(ACCOUNT, UsageVendor::Anthropic, &body, generation)
        .is_ok()
}

#[test]
fn every_accepted_reading_is_recorded_once_with_its_source() {
    let rows = [
        ("anthropic headers", ReadingSource::Response, 0.5),
        ("codex headers", ReadingSource::Response, 0.5),
        ("a stream's first chunk", ReadingSource::Response, 0.5),
        ("a poll", ReadingSource::Poll, 0.5),
    ];
    for (name, source, used) in rows {
        // Arrange
        let (router, recorded) = recorded_router();

        // Act
        match name {
            "anthropic headers" => respond(&router, ACCOUNT, anthropic("0.5")),
            "codex headers" => respond(&router, ACCOUNT, codex("50")),
            "a stream's first chunk" => {
                let mut feed =
                    FirstChunkFeed::armed(Arc::clone(&router.quota_store), Some(seat(ACCOUNT)));
                for _ in 0..2 {
                    feed.offer(&ChatChunk {
                        upstream_meta: Some(anthropic("0.5")),
                        ..Default::default()
                    });
                }
            }
            _ => assert!(poll(&router, 50), "premise: accepted"),
        }

        // Assert
        assert_eq!(
            recorded.seen(),
            [(ACCOUNT.to_string(), source, vec![used])],
            "{name}"
        );
    }
}

#[test]
fn a_refused_or_unconfigured_reading_is_not_recorded() {
    // Arrange: a reading at 90% that each lower reading contradicts. The
    // lower ones differ, since three that agree would be a correction.
    let (router, recorded) = recorded_router();
    respond(&router, ACCOUNT, anthropic("0.9"));
    assert_eq!(recorded.seen().len(), 1, "premise: the first is accepted");

    // Act
    respond(&router, ACCOUNT, anthropic("0.1"));
    respond(&router, ACCOUNT, codex("30"));
    assert!(!poll(&router, 50), "premise: the poll is refused");
    respond(&router, "anthropic#gone", anthropic("0.5"));
    respond(&router, "anthropic#gone", codex("50"));

    // Assert
    assert_eq!(recorded.seen().len(), 1, "{:?}", recorded.seen());
}

#[test]
fn a_header_family_with_no_readable_window_is_not_recorded() {
    let (router, recorded) = recorded_router();
    let mut quota = AnthropicUnifiedQuota::default();
    quota.representative_claim = Some("five_hour".into());

    respond(
        &router,
        ACCOUNT,
        UpstreamMeta::from_anthropic_unified(quota),
    );

    assert!(recorded.seen().is_empty(), "{:?}", recorded.seen());
}

#[test]
fn forgetting_an_accounts_readings_tells_the_recorder() {
    let (router, recorded) = recorded_router();

    router.forget_account_readings([ACCOUNT]);

    assert_eq!(*recorded.forgotten.lock(), [ACCOUNT]);
}

/// Reads the meter and the credential record from inside the callback.
struct Reentrant {
    router: Arc<OnceLock<Weak<Router>>>,
}

impl ReadingRecorder for Reentrant {
    fn record(&self, account: &str, _: &AcceptedReading) {
        let router = self.router.get().and_then(Weak::upgrade).expect("alive");
        let _ = router.account_readings(&ObservationStamp::now());
        let _ = router.acquire_credential_generation(account);
    }

    fn forget(&self, _: &str) {
        let router = self.router.get().and_then(Weak::upgrade).expect("alive");
        let _ = router.account_readings(&ObservationStamp::now());
    }
}

#[test]
fn the_recorder_runs_with_no_meter_or_credential_lock_held() {
    // Arrange
    let slot = Arc::new(OnceLock::new());
    let router = Arc::new(router().with_reading_recorder(Arc::new(Reentrant {
        router: Arc::clone(&slot),
    })));
    slot.set(Arc::downgrade(&router)).expect("set once");
    let (done, finished) = std::sync::mpsc::channel();

    // Act: a lock still held would block this thread for good.
    std::thread::spawn(move || {
        respond(&router, ACCOUNT, anthropic("0.5"));
        respond(&router, ACCOUNT, codex("50"));
        assert!(poll(&router, 60), "premise: accepted");
        router.forget_account_readings([ACCOUNT]);
        let _ = done.send(());
    });

    // Assert
    finished
        .recv_timeout(Duration::from_mins(1))
        .expect("the recorder ran under a lock it needs");
}
