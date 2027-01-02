//! Where a router built from config puts its openai-responses cookie jar:
//! the production build follows `ROUTECTL_COOKIE_FILE`, while the test
//! variant uses only the path it is handed. Each case runs in a child process
//! whose override names a probe in scratch.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_router::{Config, ModelEntry, ProviderEntry, Router};
use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};

use super::{build_router_from_config, build_router_from_config_with_cookie_path_for_tests};

/// Long enough for a probe event that already happened to be recorded.
const SETTLE: Duration = Duration::from_millis(300);
/// The bound on waiting for an event that must happen.
const BOUND: Duration = Duration::from_secs(5);

fn config() -> Arc<Config> {
    let entry = ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
        .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
        .with_openai_responses_base_url("https://api.openai.com/v1");
    Arc::new(Config {
        providers: BTreeMap::from([("probe".to_string(), entry)]),
        models: BTreeMap::from([("m".to_string(), ModelEntry::new("probe", "gpt-5"))]),
        ..Default::default()
    })
}

fn secrets() -> Arc<dyn SecretStore> {
    Arc::new(MemoryStore::new())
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

/// Whether the override was read while `build` ran, and replaced once the
/// router was dropped and its saves drained.
fn observe(over: &Path, build: impl std::future::Future<Output = Router>) -> (bool, bool) {
    single_blocking_thread_runtime().block_on(async {
        let probe = CookieFileProbe::arm(over);
        let router = build.await;
        let read = probe.was_read_within(BOUND);
        drop(router);
        drain_blocking_pool().await;
        (read, probe.was_replaced_within(BOUND))
    })
}

#[test]
fn the_production_build_reads_and_replaces_the_override_path() {
    run(
        "the_production_build_reads_and_replaces_the_override_path",
        |over, _| {
            // Act
            let (read, replaced) = observe(over, async {
                build_router_from_config(config(), secrets())
                    .await
                    .expect("build router")
            });

            // Assert
            assert!(read, "control: the production build reads the override");
            assert!(
                replaced,
                "control: the production build saves over the override"
            );
        },
    );
}

#[test]
fn the_test_cookie_path_build_keeps_off_the_override() {
    run(
        "the_test_cookie_path_build_keeps_off_the_override",
        |over, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let injected = home.join("injected").join("chatgpt.json");

                // Act
                let router = build_router_from_config_with_cookie_path_for_tests(
                    config(),
                    secrets(),
                    injected.clone(),
                    true,
                )
                .await
                .expect("build router");
                let read_at_build = probe.was_read_within(SETTLE);
                drop(router);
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
fn a_build_without_the_save_leaves_its_removed_jar_folder_absent() {
    run(
        "a_build_without_the_save_leaves_its_removed_jar_folder_absent",
        |over, home| {
            single_blocking_thread_runtime().block_on(async {
                // Arrange
                let probe = CookieFileProbe::arm(over);
                let folder = home.join("jar-folder");
                std::fs::create_dir(&folder).expect("jar folder");

                // Act
                let router = build_router_from_config_with_cookie_path_for_tests(
                    config(),
                    secrets(),
                    folder.join("chatgpt.json"),
                    false,
                )
                .await
                .expect("build router");
                let read_at_build = probe.was_read_within(SETTLE);
                std::fs::remove_dir_all(&folder).expect("remove the jar folder");
                drop(router);
                drain_blocking_pool().await;

                // Assert
                assert!(!read_at_build, "the override must not be read");
                assert!(
                    !probe.was_replaced_within(SETTLE),
                    "the override must not be replaced"
                );
                assert!(
                    !folder.exists(),
                    "nothing may recreate the removed jar folder"
                );
            });
        },
    );
}
