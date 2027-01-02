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

/// Child-process cookie probes for a build whose provider construction is
/// reached only when a credential variable is set.
#[cfg(all(unix, feature = "openai-responses"))]
#[allow(dead_code)]
pub mod cookie_probe {
    use std::path::Path;
    use std::time::Duration;

    use routectl_testkit::child_process::in_child;
    use routectl_testkit::cookie_probe::CookieFileProbe;

    use super::ScratchJar;

    /// Long enough for a probe event that already happened to be recorded.
    const SETTLE: Duration = Duration::from_millis(300);
    /// The bound on waiting for an event that must happen.
    const BOUND: Duration = Duration::from_secs(5);

    /// A synthetic credential value; it is never sent anywhere.
    const SYNTHETIC_KEY: &str = "sk-synthetic-cookie-probe";

    /// What the probes saw over one build, drop and drained save.
    pub struct Seen {
        pub override_read: bool,
        pub override_replaced: bool,
        /// Whether the scratch jar was read, when one was probed.
        pub jar_read: Option<bool>,
        pub jar_replaced: Option<bool>,
    }

    /// Run `body` in a child of this test binary whose `ROUTECTL_COOKIE_FILE`
    /// names a not-yet-existing file in a scratch folder the parent owns, and
    /// whose `key` holds a synthetic credential. `body` gets the override.
    pub fn in_child_with_override_and_key(
        module: &str,
        test: &str,
        key: &str,
        body: impl FnOnce(&Path),
    ) {
        let scratch = tempfile::tempdir().expect("override scratch");
        let folder = scratch.path().join("override");
        std::fs::create_dir(&folder).expect("override folder");
        let planned = folder.join("chatgpt.json").display().to_string();
        let env = [
            ("ROUTECTL_COOKIE_FILE", planned),
            (key, SYNTHETIC_KEY.to_owned()),
        ];
        in_child(module, test, &env, |_| {
            let named = std::env::var_os("ROUTECTL_COOKIE_FILE").expect("the override");
            body(Path::new(&named));
        });
    }

    /// Arm a probe at `over` (and at `jar`'s path when given), run `build`,
    /// drop what it built, drain the blocking pool so a drop-time save has
    /// run, and report what each probe saw.
    pub fn observe<T>(
        over: &Path,
        jar: Option<&ScratchJar>,
        build: impl AsyncFnOnce() -> T,
    ) -> Seen {
        single_blocking_thread_runtime().block_on(async {
            let over_probe = CookieFileProbe::arm(over);
            let jar_probe = jar.map(|jar| CookieFileProbe::arm(&jar.path()));
            let built = build().await;
            let jar_read = jar_probe.as_ref().map(|p| p.was_read_within(BOUND));
            let override_read =
                over_probe.was_read_within(if jar.is_some() { SETTLE } else { BOUND });
            drop(built);
            drain_blocking_pool().await;
            let override_replaced =
                over_probe.was_replaced_within(if jar.is_some() { SETTLE } else { BOUND });
            Seen {
                override_read,
                override_replaced,
                jar_read,
                jar_replaced: jar_probe.as_ref().map(|p| p.was_replaced_within(SETTLE)),
            }
        })
    }

    /// Only the scratch jar was read, and nothing was saved anywhere.
    pub fn assert_only_the_scratch_jar_is_read(seen: &Seen) {
        assert!(!seen.override_read, "the override must not be read");
        assert!(!seen.override_replaced, "the override must not be replaced");
        assert_eq!(seen.jar_read, Some(true), "the build reads the scratch jar");
        assert_eq!(
            seen.jar_replaced,
            Some(false),
            "the scratch jar is not saved"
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
}
