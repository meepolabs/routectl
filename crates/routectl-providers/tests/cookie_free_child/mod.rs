//! Run a test body that builds an openai-responses provider in a child of
//! the test binary (see `routectl_testkit::child_process::in_child`). The
//! provider resolves its cookie jar path from the environment, and the
//! child's environment names only its own scratch config folder, so no
//! inherited `ROUTECTL_COOKIE_FILE` or config folder is read or written.

/// Variables a snapshot assertion reads to decide where snapshots live and
/// whether it may write them. The child clears its environment, so these
/// are passed on when the parent has them.
const FORWARDED: &[&str] = &[
    "CI",
    "INSTA_UPDATE",
    "INSTA_FORCE_PASS",
    "INSTA_FORCE_UPDATE",
    "INSTA_OUTPUT",
    "INSTA_REQUIRE_FULL_MATCH",
];

/// Run `body` in a child process. `module` is the caller's `module_path!()`
/// and `test` its own function name.
pub fn in_cookie_free_child(module: &str, test: &str, body: impl FnOnce()) {
    let mut env: Vec<(&str, String)> = FORWARDED
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (*key, value)))
        .collect();
    env.push(("INSTA_WORKSPACE_ROOT", workspace_root()));
    routectl_testkit::child_process::in_child(module, test, &env, |_| body());
}

/// The workspace root as Cargo saw it when it built this binary, so a
/// snapshot assertion in the child needs no `cargo metadata` call.
fn workspace_root() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .display()
        .to_string()
}
