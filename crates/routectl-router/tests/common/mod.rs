//! Shared fixtures for routectl-router integration tests.

/// A `file://` secret ref that resolves to `value`; see
/// `routectl_testkit::secret_file_ref`.
#[allow(unused_imports)]
pub use routectl_testkit::secret_file_ref as file_ref;

/// A private scratch cookie jar for openai-responses providers, so a test
/// never reads or writes the jar the default resolution names
/// (`ROUTECTL_COOKIE_FILE`, then the config folder). The jar never persists:
/// a provider saves it from `Drop` on the blocking pool, detached, so the
/// save could run after this folder is gone and recreate it.
#[cfg(feature = "openai-responses")]
#[allow(dead_code)]
pub struct ScratchJar(tempfile::TempDir);

#[cfg(feature = "openai-responses")]
#[allow(dead_code)]
impl ScratchJar {
    /// Keep the jar alive until every build that uses it has returned; the
    /// jar is read during construction.
    pub fn new() -> Self {
        Self(tempfile::tempdir().expect("scratch cookie jar folder"))
    }

    /// The jar file inside the scratch folder.
    pub fn path(&self) -> std::path::PathBuf {
        self.0.path().join("chatgpt.json")
    }

    /// `opts` with this jar in place of the default resolution, and no save.
    pub fn options(&self, opts: routectl_router::BuildOptions) -> routectl_router::BuildOptions {
        opts.with_cookie_path_for_tests(self.path())
            .with_persist_cookie_jar(false)
    }

    /// A provider over `cfg` on this jar, with no save.
    pub fn provider(
        &self,
        mut cfg: routectl_providers::openai_responses::OpenAiResponsesConfig,
    ) -> routectl_providers::openai_responses::OpenAiResponsesProvider {
        cfg.persist_cookie_jar = false;
        routectl_providers::openai_responses::OpenAiResponsesProvider::new_with_cookie_path_for_tests(
            cfg,
            self.path(),
        )
    }
}
