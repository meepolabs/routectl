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
    let ns = match id {
        libc::CLOCK_REALTIME | libc::CLOCK_REALTIME_COARSE => WALL_NS.load(Ordering::SeqCst),
        libc::CLOCK_MONOTONIC
        | libc::CLOCK_MONOTONIC_COARSE
        | libc::CLOCK_MONOTONIC_RAW
        | libc::CLOCK_BOOTTIME => MONOTONIC_NS.load(Ordering::SeqCst),
        _ => return kernel_clock(id, ts),
    };
    // SAFETY: `ts` is valid for writes per this function's contract.
    unsafe {
        (*ts).tv_sec = ns.div_euclid(NS_PER_SEC);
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
        assert!(!HELD.swap(true, Ordering::SeqCst), "one holder at a time");
        Self(())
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
