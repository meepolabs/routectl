//! When a reading of the stored logins voids what is still under way for the
//! login before it.

use std::collections::BTreeSet;
use std::time::Duration;

use routectl_testkit::capture_events;

use super::*;
use crate::config::Config;
use crate::runtime_state::{MarkOutcome, RefreshSettlement};

const LOGIN: &str = "anthropic#a";

fn router() -> Router {
    Router::new(Arc::new(Config::default()))
}

fn missing() -> LoginReadings {
    LoginReadings::from([(LOGIN.to_string(), Some(UnusableCause::NotLoggedIn))])
}

fn stored() -> LoginReadings {
    LoginReadings::from([(LOGIN.to_string(), None)])
}

fn removed() -> BTreeSet<String> {
    BTreeSet::from([LOGIN.to_string()])
}

fn mark(router: &Router) -> Option<crate::runtime_state::Unusable> {
    router
        .account_record(Some(LOGIN))
        .and_then(|record| record.unusable())
}

#[test]
fn a_login_found_missing_voids_every_outcome_of_the_one_before_it() {
    // (case, marked by a check before the reading, named as removed)
    let rows = [
        ("in service before", false, true),
        ("in service, gone without a reload", false, false),
        ("already found missing by a check", true, true),
    ];
    for (case, is_marked, is_removed) in rows {
        // Arrange
        let router = router();
        let before = router.acquire_credential_generation(LOGIN);
        if is_marked {
            let _ =
                router.mark_credential_unusable(LOGIN, UnusableCause::NotLoggedIn, Some(before));
        }

        // Act
        let removed = if is_removed {
            removed()
        } else {
            BTreeSet::new()
        };
        router.settle_login_marks(&missing(), &removed);
        let refused = router.mark_credential_unusable(LOGIN, UnusableCause::Revoked, Some(before));
        let renewed = router.credential_refreshed_in_generation(LOGIN, before);

        // Assert
        assert_eq!(refused, MarkOutcome::Stale, "{case}");
        assert_eq!(renewed, RefreshSettlement::Stale, "{case}");
        let cause = mark(&router).map(|mark| mark.cause);
        assert_eq!(cause, Some(UnusableCause::NotLoggedIn), "{case}");
    }
}

#[test]
fn a_reading_with_nothing_new_keeps_the_generation_and_the_time_of_the_mark() {
    for (case, readings) in [("missing", missing()), ("stored", stored())] {
        // Arrange
        let router = router();
        router.settle_login_marks(&readings, &BTreeSet::new());
        let generation = router.acquire_credential_generation(LOGIN);
        let marked = mark(&router);
        std::thread::sleep(Duration::from_millis(2));

        // Act
        let events = capture_events(|| router.settle_login_marks(&readings, &BTreeSet::new()));

        // Assert
        assert_eq!(
            router.acquire_credential_generation(LOGIN),
            generation,
            "{case}"
        );
        assert_eq!(mark(&router), marked, "{case}");
        assert!(events.is_empty(), "{case}: {events:?}");
    }
}

#[test]
fn a_login_found_missing_logs_one_line_and_no_recovery() {
    let router = router();
    let _ = router.mark_credential_unusable(LOGIN, UnusableCause::Revoked, None);

    let events = capture_events(|| router.settle_login_marks(&missing(), &removed()));

    let lines: Vec<_> = events
        .iter()
        .map(|event| (event.field("event"), event.field("cause")))
        .collect();
    assert_eq!(lines, [(Some("seat_unusable"), Some("not_logged_in"))]);
}
