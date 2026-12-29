//! A direct build of an entry the plan refuses leaves the process-global
//! codex identity unset, so the next accepted entry installs its own
//! configured version.
//!
//! `resolved_identity` is a set-once process-global, so this lives in its
//! own test binary with a SINGLE test that builds in this process; the
//! cookie probes below build only in child processes.

#![cfg(feature = "openai-responses")]

mod common;

use std::sync::Arc;

use routectl_auth::{MemoryStore, SecretStore};
use routectl_core::identity::codex::resolved_identity;
use routectl_router::{BuildOptions, Config, build_provider_with_options};

use common::ScratchJar;

/// The accepted entry's credential variable. The accepted build constructs a
/// provider only when this key is present in the environment; the probes
/// set it.
#[cfg(unix)]
const ACCEPTED_KEY: &str = "ROUTECTL_REFUSED_ENTRY_TEST_KEY";

const PROVIDERS: &str = "[providers.refused]\n\
     format = \"openai-responses\"\n\
     base_url = \"https://gateway.example/backend-api/codex\"\n\
     credential = \"oauth://codex#seat-b\"\n\
     auth = \"bearer\"\n\
     codex_version = \"9.9.9-refused\"\n\
     [providers.accepted]\n\
     format = \"openai-responses\"\n\
     base_url = \"https://api.openai.com/v1\"\n\
     credential = \"env://ROUTECTL_REFUSED_ENTRY_TEST_KEY\"\n\
     auth = \"bearer\"\n\
     codex_version = \"3.4.5-accepted\"\n";

/// The accepted entry's build, on `jar` in place of the default cookie jar.
async fn build_accepted(
    config: &Config,
    store: Arc<dyn SecretStore>,
    jar: &ScratchJar,
) -> routectl_core::Result<Arc<dyn routectl_core::Provider>> {
    build_provider_with_options(
        "accepted",
        &config.providers["accepted"],
        store,
        jar.options(BuildOptions::default()),
    )
    .await
}

#[tokio::test]
async fn a_refused_entry_does_not_seed_the_codex_identity() {
    // Arrange
    let config: Config = toml::from_str(PROVIDERS).expect("fixture parses");
    let store: Arc<dyn SecretStore> = Arc::new(MemoryStore);

    // Act
    let refused = build_provider_with_options(
        "refused",
        &config.providers["refused"],
        Arc::clone(&store),
        BuildOptions::default(),
    )
    .await;
    let jar = ScratchJar::new();
    let _accepted = build_accepted(&config, store, &jar).await;

    // Assert
    let err = refused.err().expect("the plan refuses the foreign host");
    assert!(err.to_string().contains("managed `oauth://codex`"), "{err}");
    assert_eq!(resolved_identity().version(), "3.4.5-accepted");
}

#[cfg(unix)]
mod cookie_jar {
    use super::*;
    use common::cookie_probe::{
        assert_only_the_scratch_jar_is_read, assert_the_override_is_read_and_replaced,
        in_child_with_override_and_key, observe,
    };

    #[test]
    fn the_accepted_build_with_its_key_set_reads_only_its_scratch_jar() {
        in_child_with_override_and_key(
            module_path!(),
            "the_accepted_build_with_its_key_set_reads_only_its_scratch_jar",
            ACCEPTED_KEY,
            |over| {
                // Arrange
                let config: Config = toml::from_str(PROVIDERS).expect("fixture parses");
                let jar = ScratchJar::new();

                // Act
                let seen = observe(over, Some(&jar), async || {
                    build_accepted(&config, Arc::new(MemoryStore), &jar)
                        .await
                        .expect("the accepted entry builds with its key set")
                });

                // Assert
                assert_only_the_scratch_jar_is_read(&seen);
            },
        );
    }

    #[test]
    fn the_accepted_build_on_default_options_reads_and_replaces_the_override() {
        in_child_with_override_and_key(
            module_path!(),
            "the_accepted_build_on_default_options_reads_and_replaces_the_override",
            ACCEPTED_KEY,
            |over| {
                // Arrange
                let config: Config = toml::from_str(PROVIDERS).expect("fixture parses");
                let store: Arc<dyn SecretStore> = Arc::new(MemoryStore);

                // Act
                let seen = observe(over, None, async || {
                    build_provider_with_options(
                        "accepted",
                        &config.providers["accepted"],
                        store,
                        BuildOptions::default(),
                    )
                    .await
                    .expect("the accepted entry builds with its key set")
                });

                // Assert
                assert_the_override_is_read_and_replaced(&seen);
            },
        );
    }
}
