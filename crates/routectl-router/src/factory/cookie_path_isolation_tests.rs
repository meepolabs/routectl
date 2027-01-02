//! Where a factory-built openai-responses provider reads and writes its
//! cookie jar: default options follow `ROUTECTL_COOKIE_FILE`, while options
//! carrying a test cookie path use only that path. Each case runs in a child
//! process whose override names a probe in scratch.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};

use super::{BuildOptions, build_provider_with_options};
use crate::config::ProviderEntry;

/// Long enough for a probe event that already happened to be recorded.
const SETTLE: Duration = Duration::from_millis(300);
/// The bound on waiting for an event that must happen.
const BOUND: Duration = Duration::from_secs(5);

fn entry() -> ProviderEntry {
    ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
        .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
        .with_openai_responses_base_url("https://api.openai.com/v1")
}

fn base_options() -> BuildOptions {
    BuildOptions::new().with_mint_installation_id(false)
}

/// A runtime whose blocking pool has one thread, so a blocking task spawned
/// last runs only after every blocking task queued before it has finished.
fn single_blocking_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("test runtime")
}

/// Wait until every blocking task already queued (a dropped provider's jar
/// save among them) has run.
async fn drain_blocking_pool() {
    tokio::task::spawn_blocking(|| ())
        .await
        .expect("drain task");
}

fn run(test: &str, body: impl FnOnce(&Path, &Path)) {
    in_child_with_cookie_override(module_path!(), test, body);
}

/// Build the probe entry with `opts`, drop it and drain the save, and report
/// whether the override was read at build and replaced afterwards.
fn build_and_drop(over: &Path, opts: BuildOptions) -> (bool, bool) {
    single_blocking_thread_runtime().block_on(async {
        let probe = CookieFileProbe::arm(over);
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        let provider = build_provider_with_options("probe", &entry(), secrets, opts)
            .await
            .expect("the entry builds");
        let read = probe.was_read_within(BOUND);
        drop(provider);
        drain_blocking_pool().await;
        (read, probe.was_replaced_within(BOUND))
    })
}

#[test]
fn default_options_read_and_replace_the_override_path() {
    run(
        "default_options_read_and_replace_the_override_path",
        |over, _| {
            // Act
            let (read, replaced) = build_and_drop(over, base_options());

            // Assert
            assert!(read, "control: the default build reads the override");
            assert!(
                replaced,
                "control: the default build saves over the override"
            );
        },
    );
}

#[test]
fn a_test_cookie_path_keeps_the_build_off_the_override() {
    run(
        "a_test_cookie_path_keeps_the_build_off_the_override",
        |over, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let injected = home.join("injected").join("chatgpt.json");
                let opts = base_options().with_cookie_path_for_tests(injected.clone());
                let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());

                // Act
                let provider = build_provider_with_options("probe", &entry(), secrets, opts)
                    .await
                    .expect("the entry builds");
                let read_at_build = probe.was_read_within(SETTLE);
                drop(provider);
                drain_blocking_pool().await;

                // Assert
                assert!(!read_at_build, "the override must not be read");
                assert!(
                    !probe.was_replaced_within(SETTLE),
                    "the override must not be replaced"
                );
                assert!(injected.is_file(), "the jar is saved at the injected path");
            });
        },
    );
}

#[test]
fn the_options_debug_shows_only_whether_a_test_cookie_path_is_set() {
    // Arrange
    let marker = "cookie-path-debug-marker";
    let set = BuildOptions::new().with_cookie_path_for_tests(Path::new("/x").join(marker));

    // Act
    let shown = format!("{set:?}");
    let unset = format!("{:?}", BuildOptions::new());

    // Assert
    assert!(!shown.contains(marker), "{shown}");
    assert!(shown.contains("Some(<path>)"), "{shown}");
    assert!(unset.contains("cookie_path_for_tests: None"), "{unset}");
}
