//! A private scratch cookie jar for tests that build openai-responses
//! providers, so a test never reads or writes the jar the default resolution
//! names (`ROUTECTL_COOKIE_FILE`, then the config folder).
//!
//! The jar never persists. A provider saves its jar from `Drop` on the
//! blocking pool, detached, so the save can run after the scratch folder is
//! gone and recreate it. A test about the save owns its scratch and drains
//! the pool before the folder drops instead of using this.

use std::path::PathBuf;

use crate::factory::BuildOptions;
#[cfg(feature = "openai-responses")]
use routectl_providers::openai_responses::{OpenAiResponsesConfig, OpenAiResponsesProvider};

/// A scratch folder holding the jar path. Keep it alive until every build
/// that uses it has returned; the jar is read during construction.
pub struct ScratchJar(tempfile::TempDir);

impl ScratchJar {
    pub fn new() -> Self {
        Self(tempfile::tempdir().expect("scratch cookie jar folder"))
    }

    #[cfg_attr(not(feature = "openai-responses"), allow(dead_code))]
    pub fn path(&self) -> PathBuf {
        self.0.path().join("chatgpt.json")
    }

    /// `opts` with this jar in place of the default resolution, and no save.
    pub fn options(&self, opts: BuildOptions) -> BuildOptions {
        #[cfg(feature = "openai-responses")]
        let opts = opts.with_cookie_path_for_tests(self.path());
        opts.with_persist_cookie_jar(false)
    }

    /// A provider over `cfg` on this jar, with no save.
    #[cfg(feature = "openai-responses")]
    pub fn provider(&self, mut cfg: OpenAiResponsesConfig) -> OpenAiResponsesProvider {
        cfg.persist_cookie_jar = false;
        OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, self.path())
    }
}

#[cfg(all(unix, feature = "openai-responses"))]
#[path = "cookie_jar_test_support_tests.rs"]
mod tests;
