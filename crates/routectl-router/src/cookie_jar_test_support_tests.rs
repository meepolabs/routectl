//! Both ways a test reaches a provider through [`ScratchJar`] read only the
//! scratch jar and save nothing. Each case runs in a child process whose
//! `ROUTECTL_COOKIE_FILE` names a probe, and a second probe sits at the
//! scratch jar path, so the read the build must make is observed too.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_providers::openai_responses::{AuthKind, OpenAiResponsesConfig};
use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};

use super::ScratchJar;
use crate::config::ProviderEntry;
use crate::factory::{BuildOptions, build_provider_with_options};

/// Long enough for a probe event that already happened to be recorded.
const SETTLE: Duration = Duration::from_millis(300);
/// The bound on waiting for an event that must happen.
const BOUND: Duration = Duration::from_secs(5);

/// One blocking thread, so a blocking task spawned last runs only after
/// every one queued before it (a dropped provider's save among them).
fn single_blocking_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("test runtime")
}

async fn drain_blocking_pool() {
    tokio::task::spawn_blocking(|| ())
        .await
        .expect("drain task");
}

/// What the probes saw over one build, drop and drained save.
struct Seen {
    override_read: bool,
    override_replaced: bool,
    jar_read: bool,
    jar_replaced: bool,
}

/// Arm both probes, run `build` (which returns the built provider), drop
/// what it built, drain the blocking pool, and report what each probe saw.
fn observe<T>(over: &Path, jar: &ScratchJar, build: impl AsyncFnOnce() -> T) -> Seen {
    single_blocking_thread_runtime().block_on(async {
        let over_probe = CookieFileProbe::arm(over);
        let jar_probe = CookieFileProbe::arm(&jar.path());
        let built = build().await;
        let jar_read = jar_probe.was_read_within(BOUND);
        let override_read = over_probe.was_read_within(SETTLE);
        drop(built);
        drain_blocking_pool().await;
        Seen {
            override_read,
            override_replaced: over_probe.was_replaced_within(SETTLE),
            jar_read,
            jar_replaced: jar_probe.was_replaced_within(SETTLE),
        }
    })
}

fn assert_only_the_scratch_jar_is_read(seen: &Seen) {
    assert!(!seen.override_read, "the override must not be read");
    assert!(!seen.override_replaced, "the override must not be replaced");
    assert!(seen.jar_read, "the build reads the scratch jar");
    assert!(!seen.jar_replaced, "the scratch jar must not be saved");
}

#[test]
fn a_scratch_jar_provider_reads_only_its_own_jar_and_saves_nothing() {
    in_child_with_cookie_override(
        module_path!(),
        "a_scratch_jar_provider_reads_only_its_own_jar_and_saves_nothing",
        |over, _| {
            // Arrange
            let jar = ScratchJar::new();
            let mut cfg = OpenAiResponsesConfig::new("probe", "k");
            cfg.auth_kind = AuthKind::ApiKey;

            // Act
            let seen = observe(over, &jar, async || jar.provider(cfg));

            // Assert
            assert_only_the_scratch_jar_is_read(&seen);
        },
    );
}

#[test]
fn a_scratch_jar_factory_build_reads_only_its_own_jar_and_saves_nothing() {
    in_child_with_cookie_override(
        module_path!(),
        "a_scratch_jar_factory_build_reads_only_its_own_jar_and_saves_nothing",
        |over, _| {
            // Arrange
            let jar = ScratchJar::new();
            let entry = ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
                .with_openai_responses_auth_kind(AuthKind::ApiKey)
                .with_openai_responses_base_url("https://api.openai.com/v1");
            let opts = jar.options(BuildOptions::new().with_mint_installation_id(false));
            let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());

            // Act
            let seen = observe(over, &jar, async || {
                build_provider_with_options("probe", &entry, secrets, opts)
                    .await
                    .expect("the entry builds")
            });

            // Assert
            assert_only_the_scratch_jar_is_read(&seen);
        },
    );
}
