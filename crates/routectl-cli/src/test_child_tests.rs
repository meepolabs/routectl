//! Test-only: run one test's body in a child copy of the test binary whose
//! environment is built at spawn, so a case that reads per-user file
//! locations sees only its own scratch tree and the parent process never
//! changes its own environment. The runner is
//! [`routectl_testkit::child_process`].

pub use routectl_testkit::child_process::{in_child, is_child};

/// Drive `future` on a current-thread runtime, the flavor `#[tokio::test]`
/// builds by default.
pub fn current_thread<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(future)
}

/// A multi-thread runtime whose blocking pool has one thread, so a blocking
/// task spawned last runs only after every blocking task queued before it has
/// finished.
#[cfg(unix)]
pub fn single_blocking_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("test runtime")
}

/// Wait until every blocking task already queued on a
/// [`single_blocking_thread_runtime`] (a dropped provider's jar save among
/// them) has run.
#[cfg(unix)]
pub async fn drain_blocking_pool() {
    tokio::task::spawn_blocking(|| ())
        .await
        .expect("drain task");
}

/// How long a cookie-file probe waits for an event that would already have
/// happened.
#[cfg(unix)]
pub const COOKIE_PROBE_SETTLE: std::time::Duration = std::time::Duration::from_millis(300);
