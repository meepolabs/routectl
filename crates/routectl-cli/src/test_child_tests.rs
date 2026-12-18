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
