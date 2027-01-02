//! A clock a test holds still: `Instant` and `SystemTime` both stop at one
//! point and move only when told to, so a deadline hours away is read one
//! millisecond before, at and after it.
//!
//! The seam is libc's `clock_gettime`, which this test binary defines and
//! which passes through to the kernel unless a test holds the clock. Holding it
//! stops time for the whole process, so [`with_held_clock`] runs the body in a
//! child of its own and no other test ever sees it stopped.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

const NS_PER_MS: i64 = 1_000_000;
const NS_PER_SEC: i64 = 1_000_000_000;

static HELD: AtomicBool = AtomicBool::new(false);
static MONOTONIC_NS: AtomicI64 = AtomicI64::new(0);
static WALL_NS: AtomicI64 = AtomicI64::new(0);
/// The monotonic clock's zero, in its own seconds.
static ORIGIN_SECS: AtomicI64 = AtomicI64::new(0);

fn kernel_clock(id: libc::clockid_t, ts: *mut libc::timespec) -> libc::c_int {
    // SAFETY: the raw syscall behind the libc function, given the caller's own
    // pointer under the same contract.
    unsafe { libc::syscall(libc::SYS_clock_gettime, id, ts) as libc::c_int }
}

/// Stands in for libc's symbol in this test binary.
///
/// # Safety
///
/// `ts` must be valid for writes, as for the libc function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn clock_gettime(
    id: libc::clockid_t,
    ts: *mut libc::timespec,
) -> libc::c_int {
    if !HELD.load(Ordering::SeqCst) {
        return kernel_clock(id, ts);
    }
    let (origin, ns) = match id {
        libc::CLOCK_REALTIME | libc::CLOCK_REALTIME_COARSE => (0, WALL_NS.load(Ordering::SeqCst)),
        libc::CLOCK_MONOTONIC
        | libc::CLOCK_MONOTONIC_COARSE
        | libc::CLOCK_MONOTONIC_RAW
        | libc::CLOCK_BOOTTIME => (
            ORIGIN_SECS.load(Ordering::SeqCst),
            MONOTONIC_NS.load(Ordering::SeqCst),
        ),
        _ => return kernel_clock(id, ts),
    };
    // SAFETY: `ts` is valid for writes per this function's contract.
    unsafe {
        (*ts).tv_sec = origin + ns.div_euclid(NS_PER_SEC);
        (*ts).tv_nsec = ns.rem_euclid(NS_PER_SEC);
    }
    0
}

/// Both clocks, held until dropped.
pub struct HeldClock(());

impl HeldClock {
    /// Stop both clocks at the present, the wall clock at a whole millisecond:
    /// the ledger stores milliseconds, so an instant a whole number of
    /// milliseconds later reads back exactly after a restart.
    pub fn hold() -> Self {
        let read = |id| {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            assert_eq!(kernel_clock(id, &raw mut ts), 0, "the kernel clock reads");
            ts.tv_sec * NS_PER_SEC + ts.tv_nsec
        };
        MONOTONIC_NS.store(read(libc::CLOCK_MONOTONIC), Ordering::SeqCst);
        let wall = read(libc::CLOCK_REALTIME);
        WALL_NS.store(wall / NS_PER_MS * NS_PER_MS, Ordering::SeqCst);
        ORIGIN_SECS.store(0, Ordering::SeqCst);
        assert!(!HELD.swap(true, Ordering::SeqCst), "one holder at a time");
        Self(())
    }

    /// [`Self::hold`] on a machine that started `uptime` ago and whose `Instant`
    /// has no value before that start, as on Windows: the monotonic clock counts
    /// from the lowest second an `Instant` can hold.
    pub fn hold_with_uptime(uptime: Duration) -> Self {
        let held = Self::hold();
        let ns = i64::try_from(uptime.as_nanos()).expect("a representable uptime");
        MONOTONIC_NS.store(ns, Ordering::SeqCst);
        ORIGIN_SECS.store(i64::MIN, Ordering::SeqCst);
        held
    }

    /// Move both clocks forward together.
    pub fn advance(&self, by: Duration) {
        let ns = i64::try_from(by.as_nanos()).expect("a representable step");
        MONOTONIC_NS.fetch_add(ns, Ordering::SeqCst);
        WALL_NS.fetch_add(ns, Ordering::SeqCst);
    }
}

impl Drop for HeldClock {
    fn drop(&mut self) {
        HELD.store(false, Ordering::SeqCst);
    }
}

/// Run `body` in a child process of its own, so it may hold the clock. `module`
/// and `test` select the calling test, as for `test_child::in_child`.
pub fn with_held_clock(module: &str, test: &str, env: &[(&str, String)], body: impl FnOnce()) {
    crate::test_child::in_child(module, test, env, |_| body());
}

#[test]
fn the_held_clock_stops_and_moves_both_clocks_and_then_lets_go() {
    use std::time::{Instant, SystemTime};
    with_held_clock(
        module_path!(),
        "the_held_clock_stops_and_moves_both_clocks_and_then_lets_go",
        &[],
        || {
            let pause = || std::thread::sleep(Duration::from_millis(5));
            let held = HeldClock::hold();
            let (mono, wall) = (Instant::now(), SystemTime::now());
            pause();
            assert_eq!((mono, wall), (Instant::now(), SystemTime::now()));

            let step = Duration::from_hours(50) + Duration::from_millis(1);
            held.advance(step);
            assert_eq!(mono.elapsed(), step);
            assert_eq!(wall.elapsed().expect("forward"), step);

            drop(held);
            let real = Instant::now();
            pause();
            assert!(real.elapsed() >= Duration::from_millis(5), "released");
        },
    );
}

#[test]
fn a_clock_held_with_an_uptime_has_no_instant_before_the_start() {
    use std::time::Instant;
    with_held_clock(
        module_path!(),
        "a_clock_held_with_an_uptime_has_no_instant_before_the_start",
        &[],
        || {
            let uptime = Duration::from_hours(1);
            let _held = HeldClock::hold_with_uptime(uptime);
            let now = Instant::now();
            let start = now.checked_sub(uptime).expect("the start itself");
            assert_eq!(now.duration_since(start), uptime);
            assert_eq!(now.checked_sub(uptime + Duration::from_nanos(1)), None);
        },
    );
}
