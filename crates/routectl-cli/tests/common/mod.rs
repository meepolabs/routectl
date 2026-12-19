//! Thin re-export of the shared contract-test fixture builders and the
//! testkit secret-ref helper, plus the cli-only `replay` harness and
//! `readiness` polling submodules.
//!
//! The single source of truth for the canonical-request /
//! canonical-response builders lives in `routectl_core::test_utils`
//! (gated behind the `test-utils` feature, enabled here as a
//! dev-dependency). This shim exists so the ingress contract tests can
//! keep referring to `common::scenarios::*` and the bare helpers
//! (`common::user_msg`, etc.) unchanged, while `replay` stays local to
//! this crate (it depends on cli-side fixtures and harness code).
//!
//! A daemon booted here (`serve_on_listener` and its siblings) runs the
//! background usage poll whenever a credential store opens, and the poll
//! sends a managed login's token to its vendor once the seat is due. That
//! never leaves a test: integration tests build this crate with its
//! `test-utils` feature, under which the poll's HTTP client resolves no host
//! name (`tests/usage_poll_fence.rs` holds that). Do not weaken that fence
//! to make a poll reach a stub; a poll test belongs in the crate, against a
//! TLS front with its host pinned.

pub mod readiness;
pub mod replay;

/// A `file://` secret ref that resolves to `value`; see
/// `routectl_testkit::secret_file_ref`.
#[allow(unused_imports)]
pub use routectl_testkit::secret_file_ref as file_ref;

// Not every test binary uses the scenario builders (e.g. the replay
// binaries touch only `common::replay`); the glob re-export is dead in
// those compilation units, which is expected for a shared module.
#[allow(unused_imports)]
pub use routectl_core::test_utils::*;

/// Return a copy of `config` whose `usage.db_path` points at a unique,
/// per-process path so a booted server's usage writer NEVER touches the
/// real `~/.config/routectl/usage.db` (the `UsageConfig` default).
///
/// The base dir is created once per test process (`OnceLock`) under
/// `$TMPDIR/routectl-usage-test-<pid>-<nonce>`, created exclusively so this
/// process never adopts a path that already exists, and the per-call filename is
/// made unique by an atomic counter. The dir is deliberately persistent and
/// leaked rather than guarded by a `tempfile::TempDir`: each server runs
/// detached for the whole test process and the tests never await its
/// shutdown, so a scoped guard could drop (and delete the path) while the
/// writer still holds the open DB handle. Instead, the first call in each
/// process reaps the dirs of earlier, dead processes
/// (`routectl_testkit::temp_reaper`), which bounds what accumulates.
#[allow(dead_code)]
pub fn isolate_usage_db(
    config: std::sync::Arc<routectl_router::Config>,
) -> std::sync::Arc<routectl_router::Config> {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    static BASE: OnceLock<std::path::PathBuf> = OnceLock::new();
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let base = BASE.get_or_init(|| {
        routectl_testkit::temp_reaper::reap_stale_test_dirs();
        routectl_testkit::temp_reaper::create_usage_dir()
    });
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = base.join(format!("usage-{n}.db"));

    let mut cfg = (*config).clone();
    cfg.usage.db_path = path;
    std::sync::Arc::new(cfg)
}

/// Run `test` (the caller's own `#[test]` fn name, `module` its
/// `module_path!()`) in a child of this test binary whose environment is built
/// at spawn, driving `body` there on a current-thread runtime. For a test that
/// boots an in-process daemon: the daemon's providers resolve their per-user
/// files, cookie jar included, under the child's scratch config home, and the
/// runtime and its blocking work end before the parent removes that scratch.
#[allow(dead_code)]
pub fn in_child(module: &str, test: &str, body: impl std::future::Future<Output = ()>) {
    routectl_testkit::child_process::in_child(module, test, &[], |_home| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(body);
    });
}

/// Cookie-jar probes around one build of an openai-responses provider, for a
/// test body already running in a child whose `ROUTECTL_COOKIE_FILE` names
/// `over` (see `routectl_testkit::cookie_probe::in_child_with_cookie_override`).
#[cfg(unix)]
#[allow(dead_code)]
pub mod cookie_probe {
    use std::path::Path;
    use std::time::Duration;

    use routectl_testkit::cookie_probe::CookieFileProbe;

    /// Long enough for a probe event that already happened to be recorded.
    const SETTLE: Duration = Duration::from_millis(300);
    /// The bound on waiting for an event that must happen.
    const BOUND: Duration = Duration::from_secs(5);

    /// What the probes saw over one build, drop and drained save.
    pub struct Seen {
        pub override_read: bool,
        pub override_replaced: bool,
        /// Whether the scratch jar was read and replaced, when one was probed.
        pub jar: Option<(bool, bool)>,
    }

    /// Arm a probe at `over` (and at `jar` when given), run `build` inside a
    /// runtime, drop what it built there, drain the blocking pool so a
    /// drop-time save has run, and report what each probe saw.
    pub fn observe<T>(over: &Path, jar: Option<&Path>, build: impl FnOnce() -> T) -> Seen {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .expect("test runtime");
        runtime.block_on(async {
            let over_probe = CookieFileProbe::arm(over);
            let jar_probe = jar.map(CookieFileProbe::arm);
            let built = build();
            let wait = if jar_probe.is_some() { SETTLE } else { BOUND };
            let jar_read = jar_probe.as_ref().map(|p| p.was_read_within(BOUND));
            let override_read = over_probe.was_read_within(wait);
            drop(built);
            tokio::task::spawn_blocking(|| ())
                .await
                .expect("drain the blocking pool");
            Seen {
                override_read,
                override_replaced: over_probe.was_replaced_within(wait),
                jar: jar_probe
                    .as_ref()
                    .map(|p| (jar_read.unwrap_or(false), p.was_replaced_within(SETTLE))),
            }
        })
    }

    /// Only the scratch jar was read, and nothing was saved anywhere.
    pub fn assert_only_the_scratch_jar_is_read(seen: &Seen) {
        assert!(!seen.override_read, "the override must not be read");
        assert!(!seen.override_replaced, "the override must not be replaced");
        assert_eq!(
            seen.jar,
            Some((true, false)),
            "the build reads the scratch jar and saves nothing"
        );
    }

    /// The default resolution read the override and its save replaced it.
    pub fn assert_the_override_is_read_and_replaced(seen: &Seen) {
        assert!(
            seen.override_read,
            "control: the default build reads the override"
        );
        assert!(
            seen.override_replaced,
            "control: the default build saves over the override"
        );
    }
}
