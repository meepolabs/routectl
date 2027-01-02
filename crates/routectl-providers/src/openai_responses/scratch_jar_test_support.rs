//! Providers for tests that do not exercise the Cloudflare cookie jar: the
//! jar loads from a private scratch folder, so neither `ROUTECTL_COOKIE_FILE`
//! nor the config folder is consulted, and it is never written back, so a
//! drop's background save cannot land after the scratch folder is gone.
//! The cookie-backed client is still the one built.

use std::path::Path;

use super::{OpenAiResponsesConfig, OpenAiResponsesProvider};

/// `cfg`'s provider with its jar in a fresh scratch folder that lives through
/// the construction-time load.
pub fn provider_with_scratch_jar(cfg: OpenAiResponsesConfig) -> OpenAiResponsesProvider {
    let scratch = tempfile::tempdir().expect("cookie jar scratch");
    provider_with_jar_in(cfg, scratch.path())
}

/// `cfg`'s provider loading its jar from `chatgpt.json` in `dir`, with the
/// save on drop turned off.
pub fn provider_with_jar_in(mut cfg: OpenAiResponsesConfig, dir: &Path) -> OpenAiResponsesProvider {
    cfg.persist_cookie_jar = false;
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, dir.join("chatgpt.json"))
}
