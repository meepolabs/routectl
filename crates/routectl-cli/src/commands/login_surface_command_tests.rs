//! Loaded via `#[cfg(test)] #[path = "login_surface_command_tests.rs"] mod
//! command_tests;` in `login_surface.rs`.
//!
//! The command half, over real temp config files. The properties under test
//! are the ones no unit test on the planner can reach: that a write leaves a
//! config the shared gate accepts, that every non-accepted path leaves the
//! file BYTE-identical, and that a failure AFTER acceptance is the one
//! nonzero exit -- carrying the credential-kept wording and the same delta
//! the decline path prints.
//!
//! Every test runs with `yes = true` unless it is about the confirmation:
//! `confirm_high_consequence` declines without reading whenever stdin is not
//! a terminal, which under the test harness it never is, so `yes = false`
//! deterministically DECLINES.

use routectl_router::{CURRENT_CONFIG_VERSION, parse_config};

use std::path::{Path, PathBuf};

use routectl_testkit::ScopedEnv;

use super::{
    SkipReason, SurfaceOutcome, login_rerun_command, render_delta, rerun_instruction, skip_line,
    surface, surface_against,
};

/// A minimal config at the version this build writes, rendered from the
/// const so the next schema bump needs no fixture edit.
fn base() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\n\
         host = \"127.0.0.1\"\n\
         port = 8787\n"
    )
}

/// `base()` plus the anthropic default seat already wired into a growth
/// pool -- the shape a first login leaves behind.
fn base_with_default_seat() -> String {
    format!(
        "{}\n\
         [providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         \n\
         [pools.anthropic]\n\
         members = [\"anthropic-default\"]\n\
         accepts_new_logins = true\n",
        base()
    )
}

fn write_config(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    std::fs::write(&path, body).expect("write fixture config");
    path
}

fn read(path: &std::path::Path) -> Vec<u8> {
    std::fs::read(path).expect("read config")
}

/// Point the default config resolution at `root` (no `ROUTECTL_CONFIG`) and
/// write `body` where a bare `routectl login` would read it. Callers run
/// under `#[serial_test::serial]`.
fn write_default_config(root: &Path, body: &str) -> (PathBuf, [ScopedEnv; 2]) {
    let env = [
        ScopedEnv::set("XDG_CONFIG_HOME", root),
        ScopedEnv::unset("ROUTECTL_CONFIG"),
    ];
    let folder = routectl_core::config_dir::config_dir().expect("an absolute XDG_CONFIG_HOME");
    std::fs::create_dir_all(&folder).expect("mkdir config folder");
    (write_config(&folder, body), env)
}

// -----------------------------------------------------------------
// The accepted write: the resulting file passes the shared gate.
// -----------------------------------------------------------------

#[test]
fn an_accepted_write_lands_the_entry_and_the_pool_and_passes_the_gate() {
    for family in ["anthropic", "codex"] {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &base());
        let entry_name = format!("{family}-default");
        let credential = format!("oauth://{family}");

        // Act
        let outcome = surface(&path, family, None, true)
            .unwrap_or_else(|e| panic!("row `{family}`: a fresh write fails: {e}"));

        // Assert: the outcome names the entry, and the FILE parses,
        // validates through the same gate the reload path runs, and holds
        // the typed managed-login entry inside a growth pool.
        assert_eq!(
            outcome,
            SurfaceOutcome::Written {
                entry_name: entry_name.clone()
            },
            "row `{family}`"
        );
        let text = String::from_utf8(read(&path)).expect("utf8");
        let config = parse_config(&text)
            .unwrap_or_else(|e| panic!("row `{family}`: the written config parses: {e}"));
        assert!(
            super::gate(&text).is_ok(),
            "row `{family}`: the written config must gate:\n{text}"
        );

        let entry = config
            .providers
            .get(&entry_name)
            .unwrap_or_else(|| panic!("row `{family}`: the entry landed:\n{text}"));
        let expected = routectl_router::ProviderEntry::for_managed_login(family, credential)
            .expect("the family has a managed entry");
        assert_eq!(
            serde_json::to_value(entry).expect("entry json"),
            serde_json::to_value(&expected).expect("expected json"),
            "row `{family}`:\n{text}"
        );
        let pool = config
            .pools
            .get(family)
            .unwrap_or_else(|| panic!("row `{family}`: the pool landed:\n{text}"));
        assert_eq!(pool.members, [entry_name.as_str()], "row `{family}`");
        assert!(
            pool.accepts_new_logins,
            "row `{family}`: a pool login creates is one login may grow"
        );
    }
}

#[test]
fn a_second_labelled_login_joins_the_growth_pool_without_rewriting_its_marker() {
    // Arrange: the first seat is already pooled with the growth marker.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base_with_default_seat());

    // Act
    let outcome = surface(&path, "anthropic", Some("work"), true).expect("the join succeeds");

    // Assert
    assert_eq!(
        outcome,
        SurfaceOutcome::Written {
            entry_name: "anthropic-work".to_string()
        }
    );
    let config = parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses");
    let pool = config.pools.get("anthropic").expect("pool");
    assert_eq!(pool.members, ["anthropic-default", "anthropic-work"]);
    assert_eq!(
        config
            .providers
            .get("anthropic-work")
            .expect("entry")
            .api_key_ref(),
        Some("oauth://anthropic#work")
    );
}

/// A pinned pool (`accepts_new_logins` absent) is an operator statement
/// that only an explicit edit grows it, so a matched seat inside one is
/// never auto-joined -- and the marker itself is never flipped.
#[test]
fn a_pinned_pool_is_left_byte_identical() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let pinned = base_with_default_seat().replace("accepts_new_logins = true\n", "");
    let path = write_config(dir.path(), &pinned);
    let before = read(&path);

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("a pinned pool is not an error");

    // Assert
    assert_eq!(outcome, SurfaceOutcome::Nothing);
    assert_eq!(read(&path), before, "a pinned pool must not be rewritten");
}

/// The idempotence property: a re-login over a config that already reaches
/// the seat proposes nothing, so no write is attempted at all -- no rename,
/// therefore no file-watch event for the daemon to reload on.
#[test]
fn an_idempotent_relogin_writes_nothing_and_leaves_the_inode_alone() {
    // Arrange: the config the FIRST login produced.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());
    surface(&path, "anthropic", None, true).expect("first login writes");
    let before = read(&path);
    let before_meta = std::fs::metadata(&path).expect("metadata");

    // Act: the same login again.
    let outcome = surface(&path, "anthropic", None, true).expect("re-login is not an error");

    // Assert: nothing proposed, nothing written, and the atomic writer's
    // rename never ran (a new inode is exactly what a watcher fires on).
    assert_eq!(outcome, SurfaceOutcome::Nothing);
    assert_eq!(read(&path), before);
    let after_meta = std::fs::metadata(&path).expect("metadata");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        assert_eq!(
            before_meta.ino(),
            after_meta.ino(),
            "a rewrite would rename a new inode into place and fire the watcher"
        );
    }
    assert_eq!(
        before_meta.modified().ok(),
        after_meta.modified().ok(),
        "an unchanged config must not be touched"
    );
}

// -----------------------------------------------------------------
// Decline: byte-identical, exit 0, the delta printed for hand-pasting.
// -----------------------------------------------------------------

/// The decline is a TERMINAL-gate decision, not an EOF one: the guard fires
/// before `read_line`, so a caller whose stdin is an open-but-silent pipe
/// declines instead of hanging. The precondition is asserted explicitly
/// because it is what makes every `yes = false` test here deterministic.
#[test]
fn declining_leaves_the_file_byte_identical_and_is_not_an_error() {
    // Arrange
    use std::io::IsTerminal as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());
    let before = read(&path);
    assert!(
        !std::io::stdin().is_terminal(),
        "test harness stdin must be non-interactive for this assertion",
    );

    // Act
    let outcome = surface(&path, "anthropic", None, false).expect("declining is not an error");

    // Assert
    assert_eq!(outcome, SurfaceOutcome::Declined);
    assert_eq!(read(&path), before, "a decline must not write a byte");
}

// -----------------------------------------------------------------
// Skips: no file, a file this build must not edit, a file that does not
// parse. All exit 0 -- the credential is stored either way.
// -----------------------------------------------------------------

#[test]
fn an_absent_config_file_is_skipped_and_never_created() {
    // Arrange: an empty directory.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("no config is not an error");

    // Assert: login never creates config.toml; that is `routectl init`'s
    // decision, including where the file goes and what else it holds.
    assert_eq!(outcome, SurfaceOutcome::Skipped(SkipReason::NoConfigFile));
    assert!(!path.exists(), "login must not create a config file");
}

/// The whole printed line for a missing config file, so the command it
/// points at and every clause around it are pinned.
#[test]
fn an_absent_config_file_skip_prints_its_whole_line() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("no config is not an error");

    // Assert
    let SurfaceOutcome::Skipped(reason @ SkipReason::NoConfigFile) = &outcome else {
        panic!("expected a no-config-file skip, got {outcome:?}");
    };
    assert_eq!(
        skip_line(reason),
        "no config file yet, so nothing was written; run `routectl init` to create one, \
         then add the entry below."
    );
}

/// A previous-version config is refused, not edited: skipped with the
/// preflight's remediation, exit 0. Nonzero here would break every
/// credential-only login against a stale config.
#[test]
fn a_previous_version_config_is_skipped_with_the_version_remediation() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let stale = base().replace(
        &format!("version = {CURRENT_CONFIG_VERSION}"),
        &format!("version = {}", CURRENT_CONFIG_VERSION - 1),
    );
    let path = write_config(dir.path(), &stale);
    let before = read(&path);

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("a stale config is not an error");

    // Assert: the preflight's own wording, so the pointer cannot drift.
    let SurfaceOutcome::Skipped(SkipReason::Unwritable { detail }) = &outcome else {
        panic!("expected an unwritable skip, got {outcome:?}");
    };
    assert!(
        detail.contains(routectl_router::CONFIG_VERSION_REMEDIATION),
        "the skip must carry the preflight's remediation: {detail}"
    );
    assert_eq!(read(&path), before);
}

/// Each unwritable class prints its "Nothing was written" exactly once. A
/// refused version's preflight text already ends with that sentence (the
/// shared remediation), so the skip must not append it a second time; a
/// removed-key refusal does not, so the skip still adds it.
#[test]
fn an_unwritable_skip_says_nothing_was_written_exactly_once() {
    let at =
        |version: &str| base().replace(&format!("version = {CURRENT_CONFIG_VERSION}"), version);
    let rows = [
        (
            "previous version",
            at(&format!("version = {}", CURRENT_CONFIG_VERSION - 1)),
            true,
        ),
        ("missing version", at(""), true),
        (
            "retired capability key",
            format!("{}[bedrock]\n", base()),
            false,
        ),
    ];

    for (row, body, is_version_refusal) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &body);
        let before = read(&path);

        // Act
        let outcome = surface(&path, "anthropic", None, true).expect("a skip is not an error");

        // Assert
        let SurfaceOutcome::Skipped(reason @ SkipReason::Unwritable { detail }) = &outcome else {
            panic!("row `{row}`: expected an unwritable skip, got {outcome:?}");
        };
        assert_eq!(
            detail.contains(routectl_router::CONFIG_VERSION_REMEDIATION),
            is_version_refusal,
            "row `{row}`: the fixture must exercise the intended class: {detail}"
        );
        let shown = skip_line(reason);
        assert_eq!(
            shown.matches("Nothing was written").count(),
            1,
            "row `{row}`: {shown}"
        );
        assert!(
            shown.ends_with("Nothing was written."),
            "row `{row}`: {shown}"
        );
        assert!(!shown.ends_with(".."), "row `{row}`: {shown}");
        assert_eq!(read(&path), before, "row `{row}`: the file must not change");
    }
}

/// The whole printed line for each unwritable class, so a change to any
/// clause of it (the refusal, the remediation, the closing sentence) shows.
#[test]
fn each_unwritable_skip_prints_its_whole_line() {
    let at =
        |version: &str| base().replace(&format!("version = {CURRENT_CONFIG_VERSION}"), version);
    let previous = CURRENT_CONFIG_VERSION - 1;
    let remediation = "Move the old file aside, run `routectl init` to write a new one, and see \
                       docs/CONFIGURATION.md for the current schema. Nothing was written.";
    let rows = [
        (
            "previous version",
            at(&format!("version = {previous}")),
            format!(
                "config: config version {previous} is no longer supported; \
                 v{CURRENT_CONFIG_VERSION} required. {remediation}"
            ),
        ),
        (
            "missing version",
            at(""),
            format!(
                "config: config version missing; v{CURRENT_CONFIG_VERSION} required. \
                 {remediation}"
            ),
        ),
        (
            "retired capability key",
            format!("{}[bedrock]\n", base()),
            "config: `bedrock` is retired: nothing replaces it: client betas and body fields \
             pass through, minus what the router withholds from the lane; delete it. Nothing was \
             written."
                .to_string(),
        ),
    ];

    for (row, body, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &body);

        // Act
        let outcome = surface(&path, "anthropic", None, true).expect("a skip is not an error");

        // Assert
        let SurfaceOutcome::Skipped(reason @ SkipReason::Unwritable { .. }) = &outcome else {
            panic!("row `{row}`: expected an unwritable skip, got {outcome:?}");
        };
        assert_eq!(skip_line(reason), expected, "row `{row}`");
    }
}

/// A removed-key refusal is its own sentence: the preflight's wording, one
/// period, then "Nothing was written".
#[test]
fn a_removed_key_skip_separates_the_refusal_from_nothing_was_written_with_one_period() {
    let rows = [
        ("retired capability key", format!("{}[bedrock]\n", base())),
        (
            "retired model knob",
            format!("{}[models.fast]\nmax_thinking_budget = 1\n", base()),
        ),
        (
            "retired fidelity table",
            format!("{}[fidelity]\nprefix_impact_opt_in = []\n", base()),
        ),
    ];

    for (row, body) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &body);

        // Act
        let outcome = surface(&path, "anthropic", None, true).expect("a skip is not an error");

        // Assert
        let SurfaceOutcome::Skipped(reason @ SkipReason::Unwritable { detail }) = &outcome else {
            panic!("row `{row}`: expected an unwritable skip, got {outcome:?}");
        };
        assert!(
            !detail.ends_with('.'),
            "row `{row}`: the fixture must carry no sentence end of its own: {detail}"
        );
        assert_eq!(
            skip_line(reason),
            format!("{detail}. Nothing was written."),
            "row `{row}`"
        );
    }
}

#[test]
fn an_unwritable_detail_ending_in_a_period_is_not_given_a_second_one() {
    // Arrange
    let reason = SkipReason::Unwritable {
        detail: "the config carries a removed key.".to_string(),
    };

    // Act
    let shown = skip_line(&reason);

    // Assert
    assert_eq!(
        shown,
        "the config carries a removed key. Nothing was written."
    );
}

#[test]
fn an_unparseable_config_is_skipped_and_the_parse_error_carries_no_config_value() {
    // Arrange: the fixture's RAW toml error must itself echo the sentinel,
    // or this test is vacuous -- an error pointing at some OTHER line passes
    // the no-leak assertion with the redactor deleted. An UNQUOTED secret-
    // shaped value is the shape that does it: toml renders the offending
    // source line into the diagnostic snippet verbatim.
    let sentinel = "keep-me-exactly";
    let body = format!(
        "{}[providers.x]\n\
         format = \"openai-chat\"\n\
         base_url = \"http://127.0.0.1:1\"\n\
         credential = \"literal\"\n\
         auth = \"bearer\":{sentinel}\n",
        base()
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &body);
    let before = read(&path);

    // The premise, asserted rather than assumed: without this the test
    // cannot distinguish a working redactor from a missing one.
    let raw = parse_config(&body).expect_err("the fixture must fail to parse");
    assert!(
        raw.contains(sentinel),
        "the RAW error must echo the value, else this test proves nothing: {raw}"
    );

    // Act
    let outcome =
        surface(&path, "anthropic", None, true).expect("an unparseable config is not an error");

    // Assert: skipped, byte-identical, and the redactor kept the value the
    // raw error DID carry out of the printed detail.
    let SurfaceOutcome::Skipped(SkipReason::Unparseable { detail }) = &outcome else {
        panic!("expected an unparseable skip, got {outcome:?}");
    };
    assert!(
        !detail.contains(sentinel),
        "the parse error must not echo a config value: {detail}"
    );
    let shown = SkipReason::Unparseable {
        detail: detail.clone(),
    }
    .to_string();
    assert!(
        shown.contains("fix it, then add the entry below") && !shown.contains("migrate"),
        "the skip must say to fix the file, naming no removed command: {shown}"
    );
    assert_eq!(read(&path), before);
}

// -----------------------------------------------------------------
// Post-acceptance failure: the ONE nonzero path.
// -----------------------------------------------------------------

/// An out-of-band write between the snapshot and the commit is a conflict.
/// The snapshot is what the commit's byte comparison is made against, so
/// handing `surface_against` bytes the file no longer holds exercises
/// exactly that arm -- no thread race, no flake.
#[test]
#[serial_test::serial]
fn a_conflict_after_acceptance_is_nonzero_says_the_credential_is_kept_and_keeps_the_other_writer() {
    // Arrange: the snapshot describes a file state that another writer has
    // already replaced, in the file a bare `routectl login` resolves.
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _env) = write_default_config(dir.path(), &base());
    let stale_snapshot = read(&path);

    let other_writer = format!("{}# the other writer's bytes\n", base());
    std::fs::write(&path, &other_writer).expect("out-of-band write");

    // Act
    let err = surface_against(&path, stale_snapshot, "anthropic", None, true)
        .expect_err("a conflict after acceptance must be nonzero");

    // Assert: the wording is truthful about the credential, and it carries
    // the SAME delta the decline path prints so the operator can paste it.
    let msg = err.to_string();
    assert!(
        msg.contains("credential is stored"),
        "the failure must state the credential stands: {msg}"
    );
    assert!(
        msg.contains("Nothing was rolled back"),
        "the failure must state nothing was rolled back: {msg}"
    );
    // And it names the CLASS of failure, never the file: login resolved that
    // path itself, and this message gets pasted into bug reports.
    assert!(
        msg.contains("changed on disk"),
        "the failure must name the conflict: {msg}"
    );
    assert!(
        !msg.contains(&path.display().to_string())
            && !msg.contains(dir.path().to_str().expect("utf8 tempdir")),
        "the failure must not disclose the config path: {msg}"
    );
    let expected_delta = render_delta(
        &super::plan(
            &parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses"),
            "anthropic",
            None,
        )
        .expect("plans"),
    );
    assert!(
        msg.contains(expected_delta.trim_end()),
        "the recovery block must be the same render_delta: {msg}"
    );

    // And the file still holds the OTHER writer's bytes, untouched.
    assert_eq!(
        String::from_utf8(read(&path)).expect("utf8"),
        other_writer,
        "a conflict must not overwrite the other writer"
    );
}

/// A conflict binds to ONE snapshot: it must not silently re-plan against
/// the fresh bytes and write anyway. Proven by the byte assertion above
/// plus this one -- the entry the plan would have created is absent.
#[test]
fn a_conflict_never_retries_against_the_fresh_bytes() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());
    let stale_snapshot = read(&path);
    std::fs::write(&path, format!("{}# raced\n", base())).expect("out-of-band write");

    // Act
    let _ = surface_against(&path, stale_snapshot, "anthropic", None, true)
        .expect_err("a conflict is nonzero");

    // Assert
    let config = parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses");
    assert!(
        config.providers.is_empty() && config.pools.is_empty(),
        "a conflict must write nothing, not retry: {config:?}"
    );
}

/// The delta `surface` shows for a `label`led anthropic login against
/// `config_text`, rendered by the planner itself.
fn labelled_delta(config_text: &str, label: &str) -> String {
    render_delta(
        &super::plan(
            &parse_config(config_text).expect("parses"),
            "anthropic",
            Some(label),
        )
        .expect("plans"),
    )
}

/// A labelled login's conflict names the exact rerun, label included, next
/// to the delta it showed, and leaves the other writer's bytes in place.
#[test]
#[serial_test::serial]
fn a_labelled_conflict_names_the_exact_rerun_and_keeps_the_other_writer() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _env) = write_default_config(dir.path(), &base());
    let stale_snapshot = read(&path);
    let other_writer = format!("{}# the other writer's bytes\n", base());
    std::fs::write(&path, &other_writer).expect("out-of-band write");

    // Act
    let msg = surface_against(&path, stale_snapshot, "anthropic", Some("work"), true)
        .expect_err("a conflict after acceptance must be nonzero")
        .to_string();

    // Assert
    assert!(
        msg.contains("re-run `routectl login anthropic --label work`"),
        "the failure must name the exact rerun: {msg}"
    );
    assert!(
        msg.contains(labelled_delta(&base(), "work").trim_end()),
        "the failure must carry the delta it showed: {msg}"
    );
    assert_eq!(
        String::from_utf8(read(&path)).expect("utf8"),
        other_writer,
        "a conflict must not overwrite the other writer"
    );
}

/// A login against a file other than the default one -- chosen with
/// `--config` or with `ROUTECTL_CONFIG` -- names that file in the rerun, so
/// the pasted command writes where the failed one meant to.
#[test]
#[serial_test::serial]
fn a_conflict_on_a_chosen_config_names_that_file_in_the_rerun() {
    let rows = [("--config flag", false), ("ROUTECTL_CONFIG", true)];
    for (row, via_env) in rows {
        // Arrange: the default resolves elsewhere; the login's file sits in
        // a folder whose name the shell would split.
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path().join("default"));
        let chosen = dir.path().join("my configs");
        std::fs::create_dir(&chosen).expect("mkdir");
        let path = write_config(&chosen, &base());
        let _env = if via_env {
            ScopedEnv::set("ROUTECTL_CONFIG", &path)
        } else {
            ScopedEnv::unset("ROUTECTL_CONFIG")
        };
        let stale_snapshot = read(&path);
        std::fs::write(&path, format!("{}# raced\n", base())).expect("out-of-band write");

        // Act
        let msg = surface_against(&path, stale_snapshot, "anthropic", Some("work"), true)
            .expect_err("a conflict is nonzero")
            .to_string();

        // Assert
        let expected = format!(
            "re-run `routectl --config '{}' login anthropic --label work`",
            path.display()
        );
        assert!(msg.contains(&expected), "row `{row}`: {msg}");
    }
}

/// A publish that fails (the config folder refuses new files) is the same
/// post-acceptance failure: nonzero, the credential-kept wording, the delta
/// and the rerun, and the file byte-identical.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_publish_failure_names_the_exact_rerun_and_leaves_the_file_unchanged() {
    use std::os::unix::fs::PermissionsExt;

    // Arrange: the lock file already exists, so the write gets past the
    // lock and fails where it publishes the new bytes.
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _env) = write_default_config(dir.path(), &base());
    let folder = path.parent().expect("config folder").to_path_buf();
    std::fs::write(folder.join("config.toml.lock"), b"").expect("lock file");
    let before = read(&path);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).expect("chmod");
    // Where a 0500 folder still takes new files (running as root), the
    // publish cannot fail, so there is nothing to observe.
    if std::fs::File::create(folder.join(".probe")).is_ok() {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))
            .expect("chmod back");
        return;
    }

    // Act
    let result = surface(&path, "anthropic", Some("work"), true);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).expect("chmod back");

    // Assert
    let msg = result
        .expect_err("a failed publish after acceptance must be nonzero")
        .to_string();
    for needle in [
        "credential is stored",
        "could not be written",
        "re-run `routectl login anthropic --label work`",
    ] {
        assert!(msg.contains(needle), "missing `{needle}`: {msg}");
    }
    assert!(
        msg.contains(labelled_delta(&base(), "work").trim_end()),
        "the failure must carry the delta it showed: {msg}"
    );
    assert_eq!(
        read(&path),
        before,
        "a failed publish must leave the file unchanged"
    );
}

/// Each value of the rerun is one shell word, written exactly: a plain
/// value stays bare and any other is single-quoted. A value holding a
/// control character has no exact printable form, so no command is built.
#[test]
fn the_login_rerun_is_exact_or_absent() {
    struct Row {
        name: &'static str,
        path: Option<&'static str>,
        label: Option<&'static str>,
        shown: Option<&'static str>,
    }
    let row = |name, path, label, shown| Row {
        name,
        path,
        label,
        shown,
    };
    let rows = [
        row("no label", None, None, Some("routectl login anthropic")),
        row(
            "plain",
            None,
            Some("seat-a.1_b"),
            Some("routectl login anthropic --label seat-a.1_b"),
        ),
        row(
            "space",
            None,
            Some("my seat"),
            Some("routectl login anthropic --label 'my seat'"),
        ),
        row(
            "single quote",
            None,
            Some("seat'a"),
            Some("routectl login anthropic --label 'seat'\\''a'"),
        ),
        row(
            "expansion",
            None,
            Some("$(id)"),
            Some("routectl login anthropic --label '$(id)'"),
        ),
        row(
            "path",
            Some("/srv/my cfg/config.toml"),
            Some("work"),
            Some("routectl --config '/srv/my cfg/config.toml' login anthropic --label work"),
        ),
        row("escape in label", None, Some("a\u{1b}[31mb"), None),
        row("newline in label", None, Some("a\nb"), None),
        row(
            "control in path",
            Some("/srv/a\u{7}b/config.toml"),
            None,
            None,
        ),
    ];
    for r in rows {
        assert_eq!(
            login_rerun_command(r.path.map(Path::new), "anthropic", r.label).as_deref(),
            r.shown,
            "row `{}`",
            r.name
        );
    }
}

/// The default file is left unnamed only when a bare rerun reaches it: with
/// `ROUTECTL_CONFIG` set elsewhere, `--config <default file>` must be kept.
#[test]
#[serial_test::serial]
fn the_default_file_is_named_when_routectl_config_points_elsewhere() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _env) = write_default_config(dir.path(), &base());
    let elsewhere = dir.path().join("other.toml");

    // Act
    let bare = rerun_instruction(&path, "anthropic", None);
    let _redirect = ScopedEnv::set("ROUTECTL_CONFIG", &elsewhere);
    let redirected = rerun_instruction(&path, "anthropic", None);

    // Assert
    assert_eq!(bare, "re-run `routectl login anthropic`");
    assert_eq!(
        redirected,
        format!(
            "re-run `routectl --config {} login anthropic`",
            crate::commands::seat::shell_word(path.to_str().expect("utf8 tempdir"))
        )
    );
}

/// When no exact command exists, the recovery names only the vendor and
/// prints no `--label` or `--config` word at all.
#[test]
#[serial_test::serial]
fn a_control_character_label_prints_no_literal_rerun() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let (path, _env) = write_default_config(dir.path(), &base());

    // Act
    let printable = rerun_instruction(&path, "anthropic", Some("work"));
    let control = rerun_instruction(&path, "anthropic", Some("wo\u{1b}[2Jrk"));

    // Assert: the printable label gets the literal command; the control one
    // gets the vendor-only instruction.
    assert_eq!(printable, "re-run `routectl login anthropic --label work`");
    assert_eq!(
        control,
        "re-run the same `routectl login anthropic` command"
    );
}

// -----------------------------------------------------------------
// Availability: the routing gap, on the write and Nothing paths.
// -----------------------------------------------------------------

/// The scans run against the config that was just COMMITTED, not the
/// pre-write one -- the entry they ask about only exists in the candidate.
#[test]
fn the_written_config_is_the_one_the_availability_scan_reads() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());

    // Act
    surface(&path, "anthropic", None, true).expect("writes");
    let config = parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses");

    // Assert: the scan finds the just-written entry pooled, and reports the
    // model gap against the POOL (naming the entry would not let a second
    // seat serve the same model).
    let gap = crate::commands::login_surface_availability::availability_gap(
        &config,
        "anthropic-default",
        Some("anthropic"),
    )
    .expect("a freshly written seat has no model yet");
    assert!(gap.contains(r#"provider = "anthropic""#), "{gap}");
}

/// The no-HOME shape: with neither `XDG_CONFIG_HOME` nor a home directory
/// resolvable, `resolve_config_path` lands on a relative path whose
/// ancestors do not exist. That is still the absent-file case, not an IO
/// failure -- a credential-only login in a bare container must exit 0.
#[test]
fn a_config_path_whose_parent_directories_do_not_exist_is_the_absent_file_case() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir
        .path()
        .join("no")
        .join("such")
        .join("dir")
        .join("config.toml");

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("an absent tree is not an error");

    // Assert: skipped, and nothing was created along the way.
    assert_eq!(outcome, SurfaceOutcome::Skipped(SkipReason::NoConfigFile));
    assert!(!path.exists());
    assert!(!dir.path().join("no").exists(), "no directory was created");
}

/// The three no-write surfaces render the delta through ONE function, so
/// they cannot describe different entries. Proven by comparing what the
/// decline path prints against the planner's own render for the same
/// config -- the recovery block's copy is asserted in the conflict test.
#[test]
fn the_decline_and_the_planner_render_the_same_delta() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());
    let before = read(&path);

    let expected = render_delta(
        &super::plan(
            &parse_config(&String::from_utf8(before.clone()).expect("utf8")).expect("parses"),
            "anthropic",
            None,
        )
        .expect("plans"),
    );

    // Act: decline, then re-plan against the (unchanged) file.
    let outcome = surface(&path, "anthropic", None, false).expect("decline");

    // Assert: the file the decline left behind still plans the SAME delta,
    // which is what makes the printed block pasteable.
    assert_eq!(outcome, SurfaceOutcome::Declined);
    let after = render_delta(
        &super::plan(
            &parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses"),
            "anthropic",
            None,
        )
        .expect("plans"),
    );
    assert_eq!(after, expected);
    assert!(
        expected.contains("[providers.anthropic-default]")
            && expected.contains("[pools.anthropic]"),
        "the delta must carry both halves: {expected}"
    );
}

/// The delta that was SHOWN and the bytes that were WRITTEN must describe
/// the same config. Proven structurally: the written file, re-parsed, must
/// carry every key/value pair the printed TOML declared.
#[test]
fn every_field_of_the_shown_delta_lands_in_the_written_config() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &base());
    let planned = super::plan(
        &parse_config(&base()).expect("base parses"),
        "anthropic",
        None,
    )
    .expect("plans");
    let shown = render_delta(&planned);

    // Act
    surface(&path, "anthropic", None, true).expect("writes");

    // Assert: parse the SHOWN delta as a standalone config and compare the
    // entry and pool it declares against the file's own.
    let declared: routectl_router::Config =
        toml::from_str(&format!("version = {CURRENT_CONFIG_VERSION}\n{shown}"))
            .expect("the shown delta parses");
    let written = parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses");

    for (name, entry) in &declared.providers {
        let landed = written
            .providers
            .get(name)
            .unwrap_or_else(|| panic!("the shown entry `{name}` did not land"));
        assert_eq!(
            format!("{entry:?}"),
            format!("{landed:?}"),
            "shown and written entry `{name}` disagree"
        );
    }
    for (name, pool) in &declared.pools {
        let landed = written
            .pools
            .get(name)
            .unwrap_or_else(|| panic!("the shown pool `{name}` did not land"));
        assert_eq!(pool.members, landed.members, "pool `{name}` members");
        assert_eq!(
            pool.accepts_new_logins, landed.accepts_new_logins,
            "the shown growth marker and the written one must agree for `{name}`"
        );
    }
}

/// The growth marker is written ONLY for a pool this edit creates. A JOIN
/// must not add it -- an operator who removed it did so deliberately, and
/// `render_delta` does not show it on a join either.
#[test]
fn joining_a_pool_never_adds_the_growth_marker_the_delta_does_not_show() {
    // Arrange: a growth pool for anthropic (so the join is allowed) plus an
    // unrelated PINNED pool that must stay pinned.
    let dir = tempfile::tempdir().expect("tempdir");
    let body = format!(
        "{}\n\
         [providers.codex-default]\n\
         format = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"oauth://codex\"\n\
         auth = \"bearer\"\n\
         \n\
         [pools.codex]\n\
         members = [\"codex-default\"]\n",
        base_with_default_seat()
    );
    let path = write_config(dir.path(), &body);

    // Act
    surface(&path, "anthropic", Some("work"), true).expect("joins");

    // Assert
    let text = String::from_utf8(read(&path)).expect("utf8");
    let config = parse_config(&text).expect("parses");
    assert!(
        !config.pools.get("codex").expect("pool").accepts_new_logins,
        "an unrelated pinned pool must stay pinned"
    );
    assert_eq!(
        text.matches("accepts_new_logins").count(),
        1,
        "a join must add no marker: {text}"
    );
}

/// A snapshot that parses but fails validation is a REPORTED skip, not a
/// nonzero exit and not a plan: a join derived from it would be planned
/// around its defects. Driven by a `[models]` table naming a provider that
/// does not exist, a defect the delta neither caused nor could fix.
#[test]
fn a_snapshot_that_fails_validation_is_skipped_unwritten_and_is_not_an_error() {
    // Arrange: a config that PARSES but does not validate, and its valid
    // control.
    let invalid = format!(
        "{}[models.ghost]\n\
         provider = \"nobody\"\n\
         upstream = \"x\"\n",
        base()
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &invalid);
    let before = read(&path);
    let control_dir = tempfile::tempdir().expect("tempdir");
    let control = write_config(control_dir.path(), &base());

    // Act
    let outcome =
        surface(&path, "anthropic", None, true).expect("an invalid snapshot must not be an error");

    // Assert
    assert!(
        matches!(
            surface(&control, "anthropic", None, true).expect("control writes"),
            SurfaceOutcome::Written { .. }
        ),
        "control: the same login against the valid base writes"
    );
    let SurfaceOutcome::Skipped(reason @ SkipReason::Invalid { errors }) = &outcome else {
        panic!("expected an invalid-snapshot skip, got {outcome:?}");
    };
    assert_eq!(read(&path), before, "an invalid snapshot writes nothing");
    assert!(
        errors.iter().any(|e| e.contains("`nobody`")),
        "the validator's finding is carried: {errors:?}"
    );
    let shown = skip_line(reason);
    assert!(shown.contains("`nobody`"), "{shown}");
    assert!(shown.contains("add the entry below"), "{shown}");
    assert!(shown.ends_with("Nothing was written."), "{shown}");
}

/// The invalid-snapshot skip prints each finding as one line with no
/// terminal control byte, whatever the validator interpolated into it.
#[test]
fn an_invalid_skip_renders_each_finding_terminal_safe() {
    // Arrange: one finding carrying an OSC title set and a newline, and a
    // plain one as the control.
    let reason = SkipReason::Invalid {
        errors: vec![
            "provider `p#\u{1b}]0;TITLE\u{7}\nconfig: forged line` must not contain `#`"
                .to_string(),
            "model `ghost` references unknown provider or pool `nobody`".to_string(),
        ],
    };

    // Act
    let shown = skip_line(&reason);

    // Assert
    assert!(!shown.contains(['\u{1b}', '\u{7}']), "{shown:?}");
    assert!(
        !shown
            .lines()
            .any(|line| line.starts_with("config: forged line")),
        "{shown:?}"
    );
    assert!(shown.contains("must not contain"), "{shown:?}");
    assert!(
        shown.contains("`nobody`"),
        "control finding kept: {shown:?}"
    );
    assert_eq!(
        shown
            .lines()
            .filter(|line| line.starts_with("  - "))
            .count(),
        2,
        "{shown:?}"
    );
}

/// A candidate the gate rejects for a reason the DELTA causes is a
/// reported value, not a nonzero exit: a valid pool already at the member
/// ceiling, which the join would push past it.
#[test]
fn a_candidate_the_gate_rejects_is_reported_and_is_not_an_error() {
    // Arrange: a valid snapshot whose growth pool is full.
    let mut body = base();
    let names: Vec<String> = (0..routectl_router::MAX_POOL_MEMBERS)
        .map(|i| format!("anthropic-s{i}"))
        .collect();
    for name in &names {
        let label = name.trim_start_matches("anthropic-");
        body.push_str(&format!(
            "[providers.{name}]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#{label}\"\n\
             auth = \"bearer\"\n"
        ));
    }
    let quoted: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
    body.push_str(&format!(
        "[pools.anthropic]\nmembers = [{}]\naccepts_new_logins = true\n",
        quoted.join(", ")
    ));
    assert!(
        super::gate(&body).is_ok(),
        "control: the full pool itself is valid"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &body);
    let before = read(&path);

    // Act
    let outcome = surface(&path, "anthropic", Some("work"), true)
        .expect("a gate rejection must not be an error");

    // Assert
    assert_eq!(outcome, SurfaceOutcome::Rejected);
    assert_eq!(read(&path), before, "a rejected candidate writes nothing");
}

/// The exit-code contract's shape, as a structural guard: inside `surface`
/// and its helpers there must be exactly ONE construction of an `Err` that
/// an operator can reach, and it must be the post-commit one. A new `?` on a
/// pre-acceptance step would silently turn a stored credential into a
/// nonzero exit -- the exact regression this guard forbids and no other test sees.
///
/// The whole file is scanned with no `#[cfg(test)]` cut: both test modules
/// here are SIDECARS, so none of their text is in this file, while cutting
/// on the first `#[cfg(test)]` truncates at the planner's own `mod tests;`
/// declaration -- which sits ABOVE the entire impure half the guard exists
/// to cover.
#[test]
fn the_only_operator_reachable_failure_is_the_post_commit_one() {
    let production = include_str!("login_surface.rs");

    let error_sites = production.matches("Error::Config(").count();
    assert_eq!(
        error_sites, 3,
        "expected exactly three `Error::Config` sites: `plan`'s two unreachable \
         refusals (no provider shape, an unparseable seat ref) and the post-commit \
         failure. A fourth means a pre-acceptance step can now exit nonzero, which \
         breaks the contract that a stored credential never fails the command."
    );
    assert!(
        production.contains("the credential is stored and remains valid"),
        "the post-commit failure must state the credential stands"
    );
}

// -----------------------------------------------------------------
// The pinned-pool invariant on the ZERO-match arm. A pinned pool (no
// `accepts_new_logins`) is an operator statement that only an explicit
// edit grows it -- and login must never flip that marker. The one-match
// arm carried this check from the start; the fresh-entry arm did not.
// -----------------------------------------------------------------

/// THE regression: a FRESH login (no entry carries the ref yet) into a
/// family whose pool is PINNED must write the account entry and leave the
/// pool byte-untouched. Before the fix this joined the pool AND flipped its
/// marker to `true`, converting a pinned pool into a growing one with no
/// operator action.
#[test]
fn a_fresh_login_never_joins_or_marks_a_pinned_family_pool() {
    // Arrange: an explicit pinned-pool config -- a pool with members and NO
    // growth marker -- and no entry yet carrying the labelled seat's ref.
    let dir = tempfile::tempdir().expect("tempdir");
    let pinned = base_with_default_seat().replace("accepts_new_logins = true\n", "");
    let path = write_config(dir.path(), &pinned);

    // Act: a fresh labelled login (zero ref matches for `#work`).
    let outcome = surface(&path, "anthropic", Some("work"), true).expect("the entry still writes");

    // Assert: the account surfaced ...
    assert_eq!(
        outcome,
        SurfaceOutcome::Written {
            entry_name: "anthropic-work".to_string()
        }
    );
    let text = String::from_utf8(read(&path)).expect("utf8");
    let config = parse_config(&text).expect("parses");
    assert_eq!(
        config
            .providers
            .get("anthropic-work")
            .expect("the new entry landed")
            .api_key_ref(),
        Some("oauth://anthropic#work")
    );

    // ... and the pinned pool is untouched, both in members and in marker.
    let pool = config.pools.get("anthropic").expect("pool");
    assert_eq!(
        pool.members,
        ["anthropic-default"],
        "a pinned pool must gain no member"
    );
    assert!(
        !pool.accepts_new_logins,
        "login must never flip an operator's pinned marker"
    );
    assert!(
        !text.contains("accepts_new_logins"),
        "the marker must not appear at all: {text}"
    );
}

/// The same invariant as RAW BYTES: the `[pools.anthropic]` block the
/// operator wrote must survive verbatim, decorations included. A parsed
/// comparison can pass while the block was rewritten.
#[test]
fn the_pinned_pool_block_survives_a_fresh_login_byte_for_byte() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let pinned = base_with_default_seat().replace("accepts_new_logins = true\n", "");
    let path = write_config(dir.path(), &pinned);

    let pool_block = |text: &str| {
        text.split("[pools.anthropic]")
            .nth(1)
            .expect("the pool block is present")
            .to_string()
    };
    let before = pool_block(&pinned);

    // Act
    surface(&path, "anthropic", Some("work"), true).expect("the entry writes");

    // Assert: the entry is appended elsewhere; the pool block itself is
    // byte-identical from its header to end of file.
    let after_text = String::from_utf8(read(&path)).expect("utf8");
    assert_eq!(
        pool_block(&after_text),
        before,
        "the pinned pool block must not be rewritten"
    );
}

/// A pool block WITHOUT the growth marker is the pinned-pool case, end to
/// end: a NEW label plans the entry only; an EXISTING seat still plans
/// nothing.
#[test]
fn a_login_over_an_explicit_pinned_pool_writes_the_entry_and_leaves_the_pool_alone() {
    // Arrange: suffixed account entries plus the plain-named pool listing
    // them, no marker.
    let mut doc: toml_edit::DocumentMut = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.anthropic-managed]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n"
    )
    .parse()
    .expect("fixture parses");
    crate::commands::edit_pipeline::upsert_pool_members(
        &mut doc,
        "anthropic",
        &["anthropic-managed"],
    )
    .expect("upsert");
    let pinned = doc.to_string();
    assert!(
        !pinned.contains("accepts_new_logins"),
        "no growth marker -- that is what makes this the pinned case"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &pinned);

    // Act: a login for a label the config does not carry.
    let outcome = surface(&path, "anthropic", Some("work"), true).expect("the entry writes");

    // Assert: entry only.
    assert_eq!(
        outcome,
        SurfaceOutcome::Written {
            entry_name: "anthropic-work".to_string()
        }
    );
    let text = String::from_utf8(read(&path)).expect("utf8");
    let config = parse_config(&text).expect("parses");
    assert!(config.providers.contains_key("anthropic-work"));
    assert_eq!(
        config.pools.get("anthropic").expect("pool").members,
        ["anthropic-managed"],
        "the pinned pool must gain no member"
    );
    assert!(!text.contains("accepts_new_logins"), "{text}");

    // And the seat the pool already lists stays a no-op.
    let before = read(&path);
    assert_eq!(
        surface(&path, "anthropic", None, true).expect("re-login"),
        SurfaceOutcome::Nothing
    );
    assert_eq!(read(&path), before);
}

/// The delta-vs-written equality in the POOL-EXISTS arm. The pool-absent
/// case is covered above; this is the one that broke -- the delta rendered a
/// one-member `Create` while the write unioned into the existing block.
///
/// A `Join`'s delta deliberately omits `accepts_new_logins` (the pool
/// already carries whatever the operator wrote), so the property is: the
/// MEMBERS the delta showed are the members that landed, and the marker is
/// untouched relative to the pre-write file. Comparing the marker against
/// the delta parsed standalone would be wrong -- an absent key reads
/// `false` there while the file legitimately holds `true`.
#[test]
fn every_field_of_the_shown_delta_lands_when_the_family_pool_already_exists() {
    // Arrange: a growth-marked pool, so the plan is a Join over an existing
    // block rather than a Create.
    let dir = tempfile::tempdir().expect("tempdir");
    let body = base_with_default_seat();
    let path = write_config(dir.path(), &body);
    let before = parse_config(&body).expect("parses");
    let shown = render_delta(&super::plan(&before, "anthropic", Some("work")).expect("plans"));

    // Act
    surface(&path, "anthropic", Some("work"), true).expect("writes");

    // Assert
    let declared: routectl_router::Config =
        toml::from_str(&format!("version = {CURRENT_CONFIG_VERSION}\n{shown}"))
            .expect("the shown delta parses");
    let written = parse_config(&String::from_utf8(read(&path)).expect("utf8")).expect("parses");
    assert!(
        declared.pools.contains_key("anthropic"),
        "the delta must describe the pool it joins: {shown}"
    );
    for (name, pool) in &declared.pools {
        let landed = written
            .pools
            .get(name)
            .unwrap_or_else(|| panic!("the shown pool `{name}` did not land"));
        assert_eq!(
            pool.members, landed.members,
            "the members the delta showed are not the members that landed for `{name}`"
        );
        assert_eq!(
            before.pools.get(name).map(|p| p.accepts_new_logins),
            Some(landed.accepts_new_logins),
            "a join must leave the growth marker of `{name}` exactly as the operator wrote it"
        );
    }
    assert!(
        !shown.contains("accepts_new_logins"),
        "a join must not show a marker it does not write: {shown}"
    );
}

// -----------------------------------------------------------------
// The printed delta must be valid TOML for every name config can hold.
// Pool member names are operator-written and only checked for
// non-emptiness, so a control character reaches the renderer.
// -----------------------------------------------------------------

/// A pool member name carrying a newline must not break the SHOWN delta.
/// `toml_edit` escapes properly on the write path, so before the fix the
/// committed file stayed valid while the printed block was unparseable --
/// an operator pasting it hit a syntax error routectl appeared to author.
#[test]
fn a_control_character_in_a_member_name_keeps_the_shown_delta_parseable() {
    // Arrange: a growth-marked pool whose existing member name embeds a
    // newline and a quote, so the join renders it into `members = [...]`.
    let hostile = "sneaky\nname\"x";
    let mut doc: toml_edit::DocumentMut = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [providers.anthropic-default]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [pools.anthropic]\n\
         accepts_new_logins = true\n"
    )
    .parse()
    .expect("fixture parses");
    crate::commands::edit_pipeline::upsert_pool_members(
        &mut doc,
        "anthropic",
        &["anthropic-default", hostile],
    )
    .expect("upsert");
    let body = doc.to_string();
    let config = parse_config(&body).expect("the fixture config parses");

    // Act
    let shown = render_delta(&super::plan(&config, "anthropic", Some("work")).expect("plans"));

    // Assert: the rendered delta is valid TOML, and the member survives the
    // round trip intact rather than being mangled or dropped.
    assert!(
        !shown.contains("sneaky\nname"),
        "a raw newline must not reach the rendered TOML: {shown:?}"
    );
    let reparsed: routectl_router::Config =
        toml::from_str(&format!("version = {CURRENT_CONFIG_VERSION}\n{shown}"))
            .unwrap_or_else(|e| panic!("the shown delta must re-parse: {e}\n{shown}"));
    let members = &reparsed.pools.get("anthropic").expect("pool").members;
    assert!(
        members.iter().any(|m| m == hostile),
        "the member must round-trip byte-exact, got {members:?}"
    );
    assert!(members.iter().any(|m| m == "anthropic-work"));
}

/// The same property on the ENTRY key rather than a member value: a label
/// with a control character reaches `toml_key`, which delegates to
/// `toml_string` for anything not a bare key.
#[test]
fn a_control_character_in_a_label_keeps_the_printed_entry_parseable() {
    // Arrange + Act
    let block = crate::commands::login_provider_block::provider_block("anthropic", Some("a\nb"))
        .expect("block");
    let shown = block.render();

    // Assert
    assert!(
        !shown.contains("a\nb"),
        "a raw newline must not reach the table key: {shown:?}"
    );
    let reparsed: routectl_router::Config = toml::from_str(&shown)
        .unwrap_or_else(|e| panic!("the printed entry must re-parse: {e}\n{shown}"));
    assert!(
        reparsed.providers.contains_key("anthropic-a\nb"),
        "the entry name must round-trip, got {:?}",
        reparsed.providers.keys().collect::<Vec<_>>()
    );
}

/// The Unreadable skip never echoes the config path, and the
/// post-acceptance failure never echoes the default one: login output gets
/// pasted into bug reports, and that path embeds the operator's home
/// directory. A file the operator chose (`--config` or `ROUTECTL_CONFIG`)
/// is printed in the rerun, since the rerun must name it.
#[test]
fn no_config_surface_message_echoes_the_config_path() {
    // Arrange: a path with a recognizable "username" segment, made
    // unreadable as a directory so the read fails with something other than
    // NotFound.
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("someoperator");
    std::fs::create_dir_all(&home).expect("mkdir");
    let path = home.join("config.toml");
    std::fs::create_dir(&path).expect("a directory where the file belongs");

    // Act
    let outcome = surface(&path, "anthropic", None, true).expect("a read failure is not an error");

    // Assert: the class, with no path anywhere in it.
    assert_eq!(outcome, SurfaceOutcome::Skipped(SkipReason::Unreadable));
    let rendered = SkipReason::Unreadable.to_string();
    assert!(
        !rendered.contains("someoperator") && !rendered.contains('/'),
        "the skip message must not disclose the path: {rendered}"
    );
}

// -----------------------------------------------------------------
// A join carries the pool's explicit cloak keys onto the new entry.
// Pool members must share their effective cloak, so a join that
// dropped them would be refused by the gate.
// -----------------------------------------------------------------

/// `base_with_default_seat()` with `cloak_lines` on the pool's first (and
/// only) member.
fn growth_pool_with_first_member_cloak(cloak_lines: &str) -> String {
    base_with_default_seat().replace(
        "auth = \"bearer\"\n",
        &format!("auth = \"bearer\"\n{cloak_lines}"),
    )
}

/// The `[providers.<name>]` block of `text`, up to the next table header.
fn provider_section<'a>(text: &'a str, name: &str) -> &'a str {
    let header = format!("[providers.{name}]\n");
    let start = text
        .find(&header)
        .unwrap_or_else(|| panic!("no `{header}` in:\n{text}"));
    let body = &text[start + header.len()..];
    let end = body.find("\n[").map_or(body.len(), |i| i + 1);
    &text[start..start + header.len() + end]
}

#[test]
fn a_join_copies_the_first_members_cloak_keys_onto_the_new_entry_and_shows_them() {
    // Arrange
    let body =
        growth_pool_with_first_member_cloak("cloak_mode = \"never\"\ncloak_strict_mode = true\n");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &body);
    let shown = render_delta(
        &super::plan(
            &parse_config(&body).expect("parses"),
            "anthropic",
            Some("work"),
        )
        .expect("plans"),
    );

    // Act
    let outcome = surface(&path, "anthropic", Some("work"), true).expect("the join writes");

    // Assert
    assert_eq!(
        outcome,
        SurfaceOutcome::Written {
            entry_name: "anthropic-work".to_string()
        }
    );
    let shown_entry = provider_section(&shown, "anthropic-work");
    assert!(
        shown_entry.contains("cloak_mode        = \"never\""),
        "{shown}"
    );
    assert!(shown_entry.contains("cloak_strict_mode = true"), "{shown}");
    let text = String::from_utf8(read(&path)).expect("utf8");
    let written = parse_config(&text).expect("parses");
    let entry = written.providers.get("anthropic-work").expect("entry");
    assert_eq!(
        entry.cloak_mode,
        Some(routectl_providers::anthropic_api::CloakMode::Never)
    );
    assert_eq!(entry.cloak_strict_mode, Some(true));
    assert_eq!(
        written.pools.get("anthropic").expect("pool").members,
        ["anthropic-default", "anthropic-work"]
    );
}

/// No explicit key on the first member means none on the new entry, even
/// when a later member spells out the default: copying an effective
/// default would write an override no operator chose.
#[test]
fn a_join_writes_no_cloak_key_the_first_member_does_not_set() {
    let rows = [
        ("no member sets one", base_with_default_seat()),
        (
            "a later member spells out the defaults",
            format!(
                "{}\n\
                 [providers.anthropic-team]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\n\
                 credential = \"oauth://anthropic#team\"\n\
                 auth = \"bearer\"\n\
                 cloak_mode = \"auto\"\n\
                 cloak_strict_mode = false\n",
                base_with_default_seat().replace(
                    "members = [\"anthropic-default\"]",
                    "members = [\"anthropic-default\", \"anthropic-team\"]",
                )
            ),
        ),
    ];

    for (row, body) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &body);

        // Act
        let outcome = surface(&path, "anthropic", Some("work"), true).expect("the join writes");

        // Assert
        assert_eq!(
            outcome,
            SurfaceOutcome::Written {
                entry_name: "anthropic-work".to_string()
            },
            "row `{row}`"
        );
        let text = String::from_utf8(read(&path)).expect("utf8");
        let entry = provider_section(&text, "anthropic-work");
        assert!(entry.contains("credential"), "row `{row}`: {entry}");
        assert!(!entry.contains("cloak"), "row `{row}`: {entry}");
    }
}

/// The pool's hand-written first member, keys out of the emitter's order
/// and commented, keeps its exact bytes while a login joins its pool.
#[test]
fn a_scrambled_commented_member_block_keeps_its_bytes_across_a_login_join() {
    // Arrange
    let hand_block = "\
[providers.anthropic-default]
cloak_strict_mode = true # keep the system prompt out
auth = \"bearer\"   # subscription token
# the default seat
credential = \"oauth://anthropic\"
cloak_mode = \"always\"
base_url = \"https://api.anthropic.com\"
format = \"anthropic-messages\"
";
    let body = format!(
        "{}\n{hand_block}\n\
         [pools.anthropic]\n\
         members = [\"anthropic-default\"]\n\
         accepts_new_logins = true\n",
        base()
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(dir.path(), &body);

    // Act
    let outcome = surface(&path, "anthropic", Some("work"), true).expect("the join writes");

    // Assert
    assert!(
        matches!(outcome, SurfaceOutcome::Written { .. }),
        "{outcome:?}"
    );
    let text = String::from_utf8(read(&path)).expect("utf8");
    assert!(text.contains(hand_block), "{text}");
    assert!(
        text.contains(r#"members = ["anthropic-default", "anthropic-work"]"#),
        "{text}"
    );
}

/// An empty inline `pools = {}` or `providers = {}` parent is a valid
/// config; a login creating its first child there writes a file that
/// reparses and gates, holding both the entry and the pool.
#[test]
fn a_login_under_an_empty_inline_parent_writes_a_valid_config() {
    let rows = [
        (
            "pools = {}",
            base().replace("[server]", "pools = {}\n[server]"),
        ),
        (
            "providers = {}",
            base().replace("[server]", "providers = {}\n[server]"),
        ),
    ];
    for (row, body) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_config(dir.path(), &body);

        // Act
        let outcome =
            surface(&path, "anthropic", None, true).unwrap_or_else(|e| panic!("row `{row}`: {e}"));

        // Assert
        assert_eq!(
            outcome,
            SurfaceOutcome::Written {
                entry_name: "anthropic-default".to_string()
            },
            "row `{row}`"
        );
        let text = String::from_utf8(read(&path)).expect("utf8");
        let config = parse_config(&text).unwrap_or_else(|e| panic!("row `{row}`: {e}"));
        assert!(super::gate(&text).is_ok(), "row `{row}`: {text}");
        assert!(
            config.providers.contains_key("anthropic-default"),
            "row `{row}`"
        );
        assert_eq!(
            config.pools.get("anthropic").expect("pool").members,
            ["anthropic-default"],
            "row `{row}`"
        );
    }
}
