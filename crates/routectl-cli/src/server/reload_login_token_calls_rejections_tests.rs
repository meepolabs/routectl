//! Which token a rejection is about. Requests on one stored login are
//! rejected with a token that a renewal or a reload has replaced by the time
//! the answer arrives.

use super::rig::Event;
use super::*;
use std::time::Duration;

/// Longer than the first rejection, the renewal it causes and the reload
/// after it take together.
const LATE: Duration = Duration::from_millis(700);

/// Requests go out 5 ms apart with the stored token. The upstream rejects
/// that token and accepts the one that replaces it.
struct Case {
    name: &'static str,
    requests: usize,
    rejects: Rejects,
    /// The request whose rejection comes late, if one does.
    late: Option<usize>,
    /// What replaces the token while both requests are out.
    event: Option<Event>,
    token_calls: usize,
}

fn cases() -> [Case; 8] {
    let renewed = |name, late| Case {
        name,
        requests: 2,
        rejects: Rejects::TheFirstToken,
        late,
        event: None,
        token_calls: 1,
    };
    let rotated = |name, requests, late, reload_after| Case {
        name,
        requests,
        rejects: Rejects::EveryTokenButTheSharedOne,
        late,
        event: Some(Event::RotatedElsewhere { reload_after }),
        token_calls: 0,
    };
    let reloaded = |name, late| rotated(name, 2, late, Duration::ZERO);
    [
        renewed("both rejected before the renewal ends", None),
        renewed("the second rejected after the renewal", Some(1)),
        renewed("the first rejected after the renewal", Some(0)),
        reloaded("both rejected after a reload", None),
        reloaded("one rejected long after a reload", Some(1)),
        Case {
            event: Some(Event::RotatedAndRebuilt),
            ..reloaded(
                "one rejected long after a reload that rebuilt the router",
                Some(1),
            )
        },
        rotated("one rejected before the reload", 1, None, LATE),
        rotated("8 rejected before the reload", 8, None, LATE),
    ]
}

#[tokio::test(start_paused = true)]
#[serial_test::serial]
async fn requests_rejected_with_a_replaced_token_are_retried_with_the_current_one() {
    let dir = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let mut faults = Vec::new();
    for case in cases() {
        for streamed in [false, true] {
            // Arrange
            let row = Row {
                rejects: case.rejects,
                ..ROW
            };
            let rig = Rig::new(&row, Clock::Held).await;
            if let Some(late) = case.late {
                let mut first = rig.world.first_answer_after.lock().unwrap();
                first.insert(late, LATE);
            }
            let traffic = Traffic::Spaced {
                requests: case.requests,
                gap_ms: 5,
            };

            let before = rig.swap.load_full();

            // Act
            let event = async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if let Some(event) = case.event {
                    rig.happen(event).await;
                }
            };
            let (answers, ()) = tokio::join!(traffic.run(&rig, row.model, streamed), event);

            // Assert
            assert!(!rig.world.wire.is_stuck(), "the clock was held");
            assert_eq!(
                !Arc::ptr_eq(&before, &rig.swap.load_full()),
                matches!(case.event, Some(Event::RotatedAndRebuilt)),
                "{}: premise: rebuilt",
                case.name
            );
            let calls = rig.world.token_calls.load(Ordering::SeqCst);
            let end = rig.end(answers.iter().flatten().all(|answer| answer == "served"));
            if calls != case.token_calls || end != End::Served {
                faults.push(format!(
                    "{}, streamed {streamed}: {calls} token calls, {end:?}, {answers:?}",
                    case.name
                ));
            }
        }
    }
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}
