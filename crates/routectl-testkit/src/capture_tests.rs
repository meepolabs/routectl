//! `tracing` keeps one process-wide record per log line of whether anyone
//! wants it. Each case here depends on what the process did before, so each
//! runs in its own child process.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;

use tracing::callsite::{self, Callsite, Identifier};
use tracing::field::{FieldSet, Value};
use tracing::level_filters::LevelFilter;
use tracing::metadata::Kind;
use tracing::subscriber::Interest;
use tracing::{Level, Metadata};

use super::{CaptureSubscriber, PERMANENT_DISPATCH, capture_events, with_subscriber};
use crate::child_process::in_child;

/// A log line that can hold the thread registering it just before "nobody
/// wants this line" is stored.
struct PausableLine {
    is_registered: AtomicBool,
    interest: AtomicU8,
}

const NEVER: u8 = 0;
const SOMETIMES: u8 = 1;
const ALWAYS: u8 = 2;

static LINE: PausableLine = PausableLine {
    is_registered: AtomicBool::new(false),
    interest: AtomicU8::new(NEVER),
};

static LINE_METADATA: Metadata<'static> = Metadata::new(
    "pausable line",
    "pausable_line",
    Level::WARN,
    None,
    None,
    None,
    FieldSet::new(&[], Identifier(&LINE)),
    Kind::EVENT,
);

struct Pause {
    reached: Sender<()>,
    release: Receiver<()>,
}

thread_local! {
    static PAUSE: RefCell<Option<Pause>> = const { RefCell::new(None) };
}

impl Callsite for PausableLine {
    fn set_interest(&self, interest: Interest) {
        if interest.is_never()
            && let Some(pause) = PAUSE.take()
        {
            pause.reached.send(()).expect("the test is waiting");
            pause.release.recv().expect("the test releases the line");
        }
        let stored = if interest.is_never() {
            NEVER
        } else if interest.is_always() {
            ALWAYS
        } else {
            SOMETIMES
        };
        self.interest.store(stored, Ordering::SeqCst);
    }

    fn metadata(&self) -> &Metadata<'_> {
        &LINE_METADATA
    }
}

/// Emit [`LINE`] with the checks `tracing::event!` makes, in its order.
fn emit_line() {
    if LINE_METADATA.level() > &LevelFilter::current() {
        return;
    }
    if !LINE.is_registered.swap(true, Ordering::SeqCst) {
        callsite::register(&LINE);
    }
    let is_wanted = match LINE.interest.load(Ordering::SeqCst) {
        NEVER => false,
        ALWAYS => true,
        _ => tracing::dispatcher::get_default(|current| current.enabled(&LINE_METADATA)),
    };
    if is_wanted {
        let no_values: [(&tracing::field::Field, Option<&dyn Value>); 0] = [];
        tracing::Event::dispatch(
            &LINE_METADATA,
            &LINE_METADATA.fields().value_set(&no_values),
        );
    }
}

/// A thread with no subscriber that reached [`LINE`] first.
struct Sibling {
    release: Sender<()>,
    thread: JoinHandle<()>,
}

impl Sibling {
    /// Returns once the sibling is held about to store "never", or is done
    /// with the line because it had no such answer to store.
    fn reaches_line() -> Self {
        let (reached, is_reached) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            PAUSE.set(Some(Pause {
                reached: reached.clone(),
                release: released,
            }));
            emit_line();
            let _ = reached.send(());
        });
        is_reached.recv().expect("the sibling reaches the line");
        Self { release, thread }
    }

    fn finish(self) {
        let _ = self.release.send(());
        self.thread.join().expect("the sibling finishes");
    }
}

#[test]
fn a_line_a_sibling_reaches_just_before_a_later_capture_is_captured() {
    in_child(
        module_path!(),
        "a_line_a_sibling_reaches_just_before_a_later_capture_is_captured",
        &[],
        |_| {
            // Arrange: one capture has come and gone, and another test's own
            // subscriber is the only one alive.
            capture_events(|| {});
            let _other_test = tracing::Dispatch::new(CaptureSubscriber::default());
            let sibling = Sibling::reaches_line();

            // Act
            let events = capture_events(|| {
                sibling.finish();
                emit_line();
            });

            // Assert
            assert_eq!(events.len(), 1);
        },
    );
}

#[test]
fn a_line_a_sibling_reaches_just_before_the_first_capture_is_captured() {
    in_child(
        module_path!(),
        "a_line_a_sibling_reaches_just_before_the_first_capture_is_captured",
        &[],
        |_| {
            // Arrange: the first capture has got as far as the permanent
            // dispatch and not yet made its own.
            LazyLock::force(&PERMANENT_DISPATCH);
            let sibling = Sibling::reaches_line();

            // Act
            let events = capture_events(|| {
                sibling.finish();
                emit_line();
            });

            // Assert
            assert_eq!(events.len(), 1);
        },
    );
}

#[test]
fn a_line_a_sibling_reaches_just_before_a_given_subscriber_runs_reaches_it() {
    in_child(
        module_path!(),
        "a_line_a_sibling_reaches_just_before_a_given_subscriber_runs_reaches_it",
        &[],
        |_| {
            // Arrange: one run has come and gone, and another test's own
            // subscriber is the only one alive.
            with_subscriber(WarnOnly::default(), || {});
            let _other_test = tracing::Dispatch::new(CaptureSubscriber::default());
            let sibling = Sibling::reaches_line();
            let own = WarnOnly::default();
            let received = Arc::clone(&own.received);

            // Act
            let out = with_subscriber(own, || {
                sibling.finish();
                emit_line();
                "out"
            });

            // Assert
            assert_eq!(out, "out");
            assert_eq!(*received.lock().expect("received"), [Level::WARN]);
        },
    );
}

/// Records the level of each event it receives; enables only WARN and above.
#[derive(Default)]
struct WarnOnly {
    received: Arc<Mutex<Vec<Level>>>,
}

impl tracing::Subscriber for WarnOnly {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= &Level::WARN
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let level = *event.metadata().level();
        self.received.lock().expect("received").push(level);
    }

    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn captures_and_a_tests_own_subscriber_each_see_exactly_what_they_enable() {
    in_child(
        module_path!(),
        "captures_and_a_tests_own_subscriber_each_see_exactly_what_they_enable",
        &[],
        |_| {
            // Arrange
            let emit = || {
                tracing::trace!("quiet");
                tracing::warn!("loud");
            };
            let levels = |events: Vec<super::CapturedEvent>| {
                events.iter().map(|event| event.level).collect::<Vec<_>>()
            };
            let own = WarnOnly::default();
            let received = Arc::clone(&own.received);

            // Act
            let before = levels(capture_events(emit));
            tracing::subscriber::with_default(own, emit);
            emit();
            let after = levels(capture_events(emit));

            // Assert
            assert_eq!(before, [Level::TRACE, Level::WARN]);
            assert_eq!(*received.lock().expect("received"), [Level::WARN]);
            assert_eq!(after, [Level::TRACE, Level::WARN]);
        },
    );
}
