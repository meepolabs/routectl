//! Where the provider reads and writes its cookie jar: the default
//! constructor follows `ROUTECTL_COOKIE_FILE`, reading it at construction and
//! replacing it on drop, while the test constructor uses only the path it is
//! handed. Each case runs in a child process whose override names a probe in
//! scratch.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use routectl_core::StaticToken;
use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};

use super::scratch_jar_test_support::provider_with_jar_in;
use super::{OpenAiResponsesConfig, OpenAiResponsesProvider};

/// Long enough for a probe event that already happened to be recorded.
const SETTLE: Duration = Duration::from_millis(300);
/// The bound on waiting for an event that must happen.
const BOUND: Duration = Duration::from_secs(5);

fn config(persist: bool) -> OpenAiResponsesConfig {
    let mut cfg = OpenAiResponsesConfig::new_with_auth(
        "openai-responses:probe",
        Arc::new(StaticToken::new("t")),
    );
    cfg.persist_cookie_jar = persist;
    cfg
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

#[test]
fn the_default_constructor_reads_the_override_path() {
    run(
        "the_default_constructor_reads_the_override_path",
        |over, _| {
            // Arrange
            let probe = CookieFileProbe::arm(over);

            // Act
            let provider = OpenAiResponsesProvider::new(config(false));

            // Assert
            assert!(
                probe.was_read_within(BOUND),
                "control: new reads the override"
            );
            assert!(!probe.was_replaced_within(SETTLE));
            drop(provider);
        },
    );
}

#[test]
fn the_default_constructor_replaces_the_override_file_on_drop() {
    run(
        "the_default_constructor_replaces_the_override_file_on_drop",
        |over, _| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let provider = OpenAiResponsesProvider::new(config(true));

                // Act
                drop(provider);
                drain_blocking_pool().await;

                // Assert
                assert!(
                    probe.was_replaced_within(BOUND),
                    "control: the drop saves over the override"
                );
            });
        },
    );
}

#[test]
fn the_test_constructor_uses_only_the_injected_path() {
    run(
        "the_test_constructor_uses_only_the_injected_path",
        |over, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let injected = home.join("injected").join("chatgpt.json");

                // Act
                let provider = OpenAiResponsesProvider::new_with_cookie_path_for_tests(
                    config(true),
                    injected.clone(),
                );
                let read_at_build = probe.was_read_within(SETTLE);
                drop(provider);
                drain_blocking_pool().await;

                // Assert
                assert!(!read_at_build, "the override must not be read");
                assert!(!probe.was_read_within(Duration::ZERO));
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
fn the_scratch_jar_helper_loads_its_own_jar_and_keeps_off_the_override() {
    run(
        "the_scratch_jar_helper_loads_its_own_jar_and_keeps_off_the_override",
        |over, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let dir = home.join("scratch-jar");
                std::fs::create_dir(&dir).expect("scratch jar folder");
                let own = CookieFileProbe::arm(&dir.join("chatgpt.json"));

                // Act
                let provider = provider_with_jar_in(config(true), &dir);
                let read_at_build = probe.was_read_within(SETTLE);
                drop(provider);
                drain_blocking_pool().await;

                // Assert
                assert!(!read_at_build, "the override must not be read");
                assert!(!probe.was_read_within(Duration::ZERO));
                assert!(
                    !probe.was_replaced_within(SETTLE),
                    "the override must not be replaced"
                );
                assert!(own.was_read_within(BOUND), "the jar loads from scratch");
            });
        },
    );
}

#[test]
fn the_scratch_jar_helper_never_saves_after_its_folder_is_gone() {
    run(
        "the_scratch_jar_helper_never_saves_after_its_folder_is_gone",
        |_, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let dir = home.join("scratch-jar");
                std::fs::create_dir(&dir).expect("scratch jar folder");
                let provider = provider_with_jar_in(config(true), &dir);
                std::fs::remove_dir(&dir).expect("remove the scratch jar folder");

                // Act
                drop(provider);
                drain_blocking_pool().await;

                // Assert
                assert!(!dir.exists(), "a drop must not recreate the jar folder");
            });
        },
    );
}
