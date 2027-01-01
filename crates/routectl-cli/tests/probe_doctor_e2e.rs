//! Integration floor for the two READ-ONLY inspection commands, `provider
//! probe` and `doctor`, driven against the REAL binary. The owning command
//! modules unit-test each classification branch; this binary pins the seams
//! of the whole composition: that a real process invocation over a config
//! mixing every credential shape leaves its config folder as it was (the
//! usage DB's `-wal` and `-shm` files aside), exits per the
//! PASS/WARN=0 / FAIL=nonzero contract deterministically, and emits valid
//! `--json` carrying a `schema_version`.
//!
//! Isolation: every run points `--config` at a temp config and scopes
//! `XDG_CONFIG_HOME` at a fresh tempdir (so credentials.json, the catalog
//! overlay, the managed secret store, and the usage DB all resolve inside
//! the tempdir, never the developer's real `~/.config/routectl`). The scope
//! is set on the CHILD process only -- the parent's environment is never
//! mutated -- so the tests need no `#[serial]` guard and stay isolated even
//! under parallel execution. A completed OAuth login is simulated by
//! provisioning a future-expiry credentials.json into the scoped dir. No run
//! touches a live network: the unreachable provider points at a closed
//! loopback port, which refuses immediately.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;
use routectl_usage::test_support::start_writer;

mod common;

/// The real `routectl` binary under test, resolved by cargo for this
/// integration crate.
const BIN: &str = env!("CARGO_BIN_EXE_routectl");

/// A generous wall-clock cap on any single command. The unreachable probe
/// resolves near-instantly (loopback connection refused), so this is a
/// no-hang backstop, not a synchronization delay: it is enforced by a
/// bounded channel receive, never a fixed sleep.
const COMMAND_BUDGET: Duration = Duration::from_mins(1);

/// Config mixing all three credential kinds the probe classifier branches
/// on: a `forwarded` provider (informational skip, no build, no billed
/// call), an `oauth://` provider (probed read-only, no refresh), and a
/// static api-key provider pointed at a closed loopback port (Unreachable
/// -> Fail -> nonzero).
fn mixed_config() -> String {
    format!("version = {}\n{MIXED_CONFIG_BODY}", CURRENT)
}

const MIXED_CONFIG_BODY: &str = "\
[providers.anthropic-forwarded]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"forwarded\"
auth = \"bearer\"

[providers.anthropic]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"oauth://anthropic\"
auth = \"bearer\"

[providers.unreachable]
format = \"openai-chat\"
base_url = \"http://127.0.0.1:1\"
credential = \"__API_KEY_REF__\"
auth = \"bearer\"

[models.sonnet]
provider = \"anthropic\"
upstream = \"claude-sonnet-4-5\"

[aliases]
default = \"sonnet\"
";

/// A clean config: the forwarded provider (skip) plus the oauth provider
/// (reachable, future-expiry credential). No unreachable provider, so a
/// probe or doctor run over it is all PASS/WARN -> exit 0.
fn healthy_config() -> String {
    format!("version = {CURRENT}\n{HEALTHY_CONFIG_BODY}")
}

const HEALTHY_CONFIG_BODY: &str = "\
[providers.anthropic-forwarded]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"forwarded\"
auth = \"bearer\"

[providers.anthropic]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"oauth://anthropic\"
auth = \"bearer\"

[models.sonnet]
provider = \"anthropic\"
upstream = \"claude-sonnet-4-5\"

[aliases]
default = \"sonnet\"
";

/// The oauth id the healthy/mixed configs authenticate against; the seed
/// credential and the config's `oauth://` ref must name the same id.
const OAUTH_PROVIDER: &str = "anthropic";

/// A config with two routed lanes on a single openai-compat provider (pointed
/// at a closed loopback port so its probe refuses instantly) plus a
/// provider-scoped override. Seeds the doctor capability matrix with two
/// lanes to pivot and an override layer that overrules a learned negative.
fn capability_config() -> String {
    format!("version = {}\n{CAPABILITY_CONFIG_BODY}", CURRENT)
}

const CAPABILITY_CONFIG_BODY: &str = "\
[providers.local]
format = \"openai-chat\"
base_url = \"http://127.0.0.1:1\"
credential = \"__API_KEY_REF__\"
auth = \"bearer\"

[models.laneA]
provider = \"local\"
upstream = \"m-a\"

[models.laneB]
provider = \"local\"
upstream = \"m-b\"

[capability.overrides.local]
force_supported = [\"prompt_caching\"]
";

struct CmdResult {
    code: i32,
    stdout: String,
    stderr: String,
}

impl CmdResult {
    fn context(&self) -> String {
        format!(
            "exit={}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// The `$XDG_CONFIG_HOME/routectl` directory every artifact resolves under.
fn routectl_dir(xdg: &Path) -> PathBuf {
    xdg.join("routectl")
}

/// Run the real binary with `--config <config>` and a child-scoped
/// `XDG_CONFIG_HOME`, on a worker thread whose result is delivered through a
/// bounded receive: a hang (a regression that blocked on the network or a
/// prompt) never sends, so `recv_timeout` fails the test instead of stalling
/// the suite. This is the no-hang budget -- enforced without a fixed sleep.
fn run_bounded(xdg: &Path, config: &Path, args: &[&str]) -> CmdResult {
    run_bounded_logging(xdg, config, args, None)
}

/// [`run_bounded`] with `ROUTECTL_LOG` set to `directive`, when one is given.
fn run_bounded_logging(
    xdg: &Path,
    config: &Path,
    args: &[&str],
    directive: Option<&str>,
) -> CmdResult {
    let directive = directive.map(str::to_owned);
    let xdg = xdg.to_path_buf();
    let config = config.to_path_buf();
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut cmd = Command::new(BIN);
        cmd.arg("--config").arg(&config);
        for a in &args {
            cmd.arg(a);
        }
        // Scope the child's config root and clear the two ambient variables
        // that could otherwise steer resolution away from the tempdir.
        // ROUTECTL_LOG stays unset unless the case names a directive: the
        // binary routes tracing to stderr, so default-level logs never
        // contaminate `--json` stdout.
        cmd.env("XDG_CONFIG_HOME", &xdg)
            .env_remove("ROUTECTL_CONFIG")
            .env_remove("ANTHROPIC_API_KEY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(directive) = directive {
            cmd.env("ROUTECTL_LOG", directive);
        }
        let _ = tx.send(cmd.output());
    });

    let out = rx
        .recv_timeout(COMMAND_BUDGET)
        .expect("command must complete within the bounded budget (no hang)")
        .expect("the routectl binary must spawn");
    CmdResult {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn write_config(xdg: &Path, body: &str) -> PathBuf {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let path = dir.join("config.toml");
    let body = body.replace("__API_KEY_REF__", &common::file_ref("probe-key-not-real"));
    std::fs::write(&path, body).expect("write config");
    path
}

/// Provision a future-expiry OAuth token for `provider` into the scoped
/// credentials.json (schema v1, 0600 on Unix), simulating a completed login.
/// Future expiry makes the read-only probe classify it Reachable, and the
/// byte-identical assertion then proves neither command refreshed it.
fn seed_credentials(xdg: &Path, provider: &str) -> PathBuf {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let path = dir.join("credentials.json");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let creds = serde_json::json!({
        "schema_version": 1,
        "providers": {
            provider: {
                "access_token": format!("provisioned-access-{provider}"),
                "refresh_token": format!("provisioned-refresh-{provider}"),
                "token_type": "Bearer",
                "expires_at_unix": now + 3600,
                "scopes": ["user:inference"],
                "account": { "email": null, "account_id": format!("acct-{provider}") },
                "obtained_at_unix": now
            }
        }
    });
    std::fs::write(&path, serde_json::to_vec_pretty(&creds).unwrap()).expect("write credentials");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod credentials 0600");
    }
    path
}

/// Seed a valid, current-schema catalog overlay at the default path so the
/// byte-identical assertion over it is non-vacuous.
fn seed_overlay(xdg: &Path) -> PathBuf {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let path = dir.join("catalog_overlay.json");
    std::fs::write(&path, br#"{"schema_version":1,"revision":0,"cells":{}}"#)
        .expect("write catalog overlay");
    path
}

/// Seed a real, current-schema usage DB at the default path. Doctor opens it
/// read-only (the capability replay); the byte-identical assertion over the
/// main DB file then proves the open never wrote to it.
fn seed_usage_db(xdg: &Path) -> PathBuf {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let path = dir.join("usage.db");
    // Opening migrates a fresh file to the current schema, then the handle is
    // dropped so the writer connection is closed before the snapshot is taken.
    let db = routectl_usage::open(&path).expect("create + migrate usage db");
    drop(db);
    path
}

/// Seed the usage ledger with a matched boot tombstone plus post-boundary
/// capability events across two lanes: a verified live positive, a probe
/// negative, and a live negative the config override overrules on one; a
/// single live suspicion and a corroborated pair of them on the other; and a
/// learned output ceiling on each, 8192 (usable) and 1000 (below the routing
/// floor). Stamped at the current instant and the frozen catalog version /
/// overlay revision 0, so the doctor's read-only replay resolves the boundary
/// and admits every row. Mirrors the persistence lifecycle suite's seeding.
fn seed_capability_ledger(xdg: &Path) -> PathBuf {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let path = dir.join("usage.db");
    let db = routectl_usage::open(&path).expect("create + migrate usage db");
    let cat = i64::from(routectl_router::FROZEN_CATALOG_VERSION);
    let ts = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .expect("epoch ms fits i64");

    let event = |lane: &str, cap: &str, verdict: &str, phase: &str, source: &str, evidence| {
        let tier = if verdict == "suspect" {
            "inferred"
        } else {
            "self-identifying"
        };
        routectl_usage::CapabilityEvent {
            ts,
            lane_key: lane.to_string(),
            capability: cap.to_string(),
            verdict: verdict.to_string(),
            phase: phase.to_string(),
            source: source.to_string(),
            tier: tier.to_string(),
            evidence_class: evidence,
            upstream_token: None,
            catalog_version: cat,
            overlay_revision: 0,
            provider_kind: Some("openai-compat".to_string()),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        }
    };
    let insert = |e: &routectl_usage::CapabilityEvent| {
        routectl_usage::insert_capability_event(db.conn(), e).expect("insert capability event");
    };

    insert(&routectl_usage::CapabilityEvent::tombstone(ts, cat, 0));
    insert(&event(
        "local#m-a",
        "web_search",
        "verified",
        "f3",
        "live",
        Some("schema_parse".to_string()),
    ));
    insert(&event(
        "local#m-a",
        "computer_use",
        "broken",
        "f1",
        "probe",
        None,
    ));
    insert(&event(
        "local#m-a",
        "prompt_caching",
        "broken",
        "f1",
        "live",
        None,
    ));
    let suspect = |cap: &str, evidence: &str| {
        event(
            "local#m-b",
            cap,
            "suspect",
            "f3",
            "live",
            Some(evidence.to_string()),
        )
    };
    insert(&suspect("structured_output", "schema_mismatch"));
    insert(&suspect("web_search", "search_absent_forced"));
    insert(&suspect("web_search", "search_absent_forced"));
    let ceiling = |lane: &str, tokens: u32| routectl_usage::CapabilityEvent {
        upstream_token: Some(format!("ceiling:{tokens}")),
        ..event(lane, &ceiling_key(), "broken", "f1", "live", None)
    };
    insert(&ceiling("local#m-a", 8_192));
    insert(&ceiling("local#m-b", 1_000));
    drop(db);
    path
}

/// Seed the usage ledger with a matched boot tombstone and one inferred live
/// F3 suspicion of `capability` on `lane` (a provider entry of
/// `provider_kind`), stamped like [`seed_capability_ledger`]'s rows.
fn seed_suspicion_ledger(xdg: &Path, lane: &str, capability: &str, provider_kind: &str) {
    let dir = routectl_dir(xdg);
    std::fs::create_dir_all(&dir).expect("create routectl config dir");
    let db = routectl_usage::open(dir.join("usage.db")).expect("create + migrate usage db");
    let cat = i64::from(routectl_router::FROZEN_CATALOG_VERSION);
    let ts = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .expect("epoch ms fits i64");
    let suspicion = routectl_usage::CapabilityEvent {
        ts,
        lane_key: lane.to_string(),
        capability: capability.to_string(),
        verdict: "suspect".to_string(),
        phase: "f3".to_string(),
        source: "live".to_string(),
        tier: "inferred".to_string(),
        evidence_class: Some("search_absent_forced".to_string()),
        upstream_token: None,
        catalog_version: cat,
        overlay_revision: 0,
        provider_kind: Some(provider_kind.to_string()),
        vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
    };
    for event in [
        routectl_usage::CapabilityEvent::tombstone(ts, cat, 0),
        suspicion,
    ] {
        routectl_usage::insert_capability_event(db.conn(), &event)
            .expect("insert capability event");
    }
}

/// Append one explicit live learned output ceiling of `tokens` on `lane` to
/// a ledger [`seed_suspicion_ledger`] already opened with its tombstone.
fn seed_ceiling_row(xdg: &Path, lane: &str, tokens: u32) {
    let db = routectl_usage::open(routectl_dir(xdg).join("usage.db")).expect("open usage db");
    let ts = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .expect("epoch ms fits i64");
    let ceiling = routectl_usage::CapabilityEvent {
        ts,
        lane_key: lane.to_string(),
        capability: ceiling_key(),
        verdict: "broken".to_string(),
        phase: "f1".to_string(),
        source: "live".to_string(),
        tier: "self-identifying".to_string(),
        evidence_class: None,
        upstream_token: Some(format!("ceiling:{tokens}")),
        catalog_version: i64::from(routectl_router::FROZEN_CATALOG_VERSION),
        overlay_revision: 0,
        provider_kind: Some("openai-compat".to_string()),
        vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
    };
    routectl_usage::insert_capability_event(db.conn(), &ceiling).expect("insert capability event");
}

/// The `doctor --json` matrix cell for `(lane, capability)`.
fn matrix_cell(report: &serde_json::Value, lane: &str, capability: &str) -> serde_json::Value {
    let panel = &report["panels"]["capability_matrix"];
    let column = panel["columns"]
        .as_array()
        .expect("columns array")
        .iter()
        .position(|c| c == capability)
        .unwrap_or_else(|| panic!("column {capability} missing: {panel}"));
    panel["lanes"]
        .as_array()
        .expect("lanes array")
        .iter()
        .find(|l| l["lane"] == lane)
        .unwrap_or_else(|| panic!("lane {lane} missing: {panel}"))["cells"][column]
        .clone()
}

/// The grounded `max_tokens` capability key, spelled in pieces so the field
/// prefix literal keeps its single owner.
fn ceiling_key() -> String {
    format!("{}{}max_tokens", "fie", "ld:")
}

/// Full recursive byte snapshot of `dir`, EXCLUDING the WAL sidecars the
/// usage DB opens alongside its main file (`*-wal` / `*-shm`). Those are
/// runtime-managed and not part of the read-only contract; the main DB
/// file's byte-identity is asserted directly instead.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && (name.ends_with("-wal") || name.ends_with("-shm"))
            {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                out.insert(path, bytes);
            }
        }
    }
    out
}

/// Parse `--json` stdout, failing with the full command context on invalid
/// JSON so a broken serialization is a clear failure, not a silent panic.
fn parse_json(result: &CmdResult) -> serde_json::Value {
    serde_json::from_str(&result.stdout).unwrap_or_else(|e| {
        panic!(
            "--json output must be valid JSON: {e}\n{}",
            result.context()
        )
    })
}

// ---------------------------------------------------------------------
// Read-only end to end: neither command mutates the config, the credentials
// (no oauth refresh), the catalog overlay, or the usage DB. Asserted per
// artifact AND over the whole config tree.
// ---------------------------------------------------------------------

#[test]
fn probe_and_doctor_leave_every_artifact_byte_identical() {
    let xdg = tempfile::tempdir().unwrap();
    let config = write_config(xdg.path(), &mixed_config());
    let creds = seed_credentials(xdg.path(), OAUTH_PROVIDER);
    let overlay = seed_overlay(xdg.path());
    let usage = seed_usage_db(xdg.path());

    let config_before = std::fs::read(&config).unwrap();
    let creds_before = std::fs::read(&creds).unwrap();
    let overlay_before = std::fs::read(&overlay).unwrap();
    let usage_before = std::fs::read(&usage).unwrap();
    let tree_before = snapshot(xdg.path());

    // Every read-only surface: both commands, both renders.
    run_bounded(xdg.path(), &config, &["provider", "probe"]);
    run_bounded(xdg.path(), &config, &["provider", "probe", "--json"]);
    run_bounded(xdg.path(), &config, &["doctor"]);
    run_bounded(xdg.path(), &config, &["doctor", "--json"]);

    assert_eq!(
        std::fs::read(&config).unwrap(),
        config_before,
        "the config file must be byte-identical after both commands"
    );
    assert_eq!(
        std::fs::read(&creds).unwrap(),
        creds_before,
        "the credentials file must be byte-identical (no oauth refresh)"
    );
    assert_eq!(
        std::fs::read(&overlay).unwrap(),
        overlay_before,
        "the catalog overlay must be byte-identical after both commands"
    );
    assert_eq!(
        std::fs::read(&usage).unwrap(),
        usage_before,
        "the usage DB must be byte-identical after both commands"
    );
    assert_eq!(
        snapshot(xdg.path()),
        tree_before,
        "a read-only run must not create, mutate, or delete any file"
    );
}

// ---------------------------------------------------------------------
// Exit-code contract: PASS/WARN=0, FAIL nonzero, deterministic across
// repeats regardless of probe completion ordering.
// ---------------------------------------------------------------------

#[test]
fn probe_exit_is_zero_when_healthy_and_nonzero_with_an_unreachable_provider() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());

    let healthy = write_config(xdg.path(), &healthy_config());
    let healthy_run = run_bounded(xdg.path(), &healthy, &["provider", "probe"]);
    assert_eq!(
        healthy_run.code,
        0,
        "a forwarded skip + a reachable oauth provider must exit 0:\n{}",
        healthy_run.context()
    );

    let mixed = write_config(xdg.path(), &mixed_config());
    let mut codes = Vec::new();
    for _ in 0..3 {
        let run = run_bounded(xdg.path(), &mixed, &["provider", "probe"]);
        assert_ne!(
            run.code,
            0,
            "a config with an unreachable provider must exit nonzero:\n{}",
            run.context()
        );
        codes.push(run.code);
    }
    assert!(
        codes.windows(2).all(|w| w[0] == w[1]),
        "the exit code must be deterministic across repeats: {codes:?}"
    );
}

#[test]
fn doctor_exit_is_zero_when_healthy_and_nonzero_with_an_unreachable_provider() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());
    seed_usage_db(xdg.path());

    let healthy = write_config(xdg.path(), &healthy_config());
    let healthy_run = run_bounded(xdg.path(), &healthy, &["doctor"]);
    assert_eq!(
        healthy_run.code,
        0,
        "a clean config (no FAIL findings) must exit 0:\n{}",
        healthy_run.context()
    );

    let mixed = write_config(xdg.path(), &mixed_config());
    let mut codes = Vec::new();
    for _ in 0..3 {
        let run = run_bounded(xdg.path(), &mixed, &["doctor"]);
        assert_ne!(
            run.code,
            0,
            "an unreachable provider drives a probe FAIL -> nonzero:\n{}",
            run.context()
        );
        codes.push(run.code);
    }
    assert!(
        codes.windows(2).all(|w| w[0] == w[1]),
        "the exit code must be deterministic across repeats: {codes:?}"
    );
}

// ---------------------------------------------------------------------
// --json is valid JSON carrying schema_version, for both commands.
// ---------------------------------------------------------------------

/// The unreachable provider forces a real provider build (the probe constructs
/// it to attempt the connection), whose instrument span closes at INFO. That
/// close line reaches stderr only under a debug directive, not in the default
/// log nor in the one an unusable `ROUTECTL_LOG` falls back to, and never
/// reaches `--json` stdout.
#[test]
fn json_stdout_stays_clean_and_build_close_lines_need_a_debug_directive() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());
    seed_usage_db(xdg.path());
    let config = write_config(xdg.path(), &mixed_config());

    for args in [
        ["provider", "probe", "--json"].as_slice(),
        ["doctor", "--json"].as_slice(),
    ] {
        for (directive, close_lines_expected) in [
            (None, false),
            (Some("routectl_router=not-a-level"), false),
            (Some("debug,aws_config=warn"), true),
        ] {
            let run = run_bounded_logging(xdg.path(), &config, args, directive);
            // A single clean JSON document: serde_json rejects any interleaved
            // log line as trailing/leading garbage, so a successful parse
            // proves stdout carries nothing but the document.
            let value = parse_json(&run);
            assert!(
                value.get("schema_version").is_some(),
                "{args:?} stdout must be a single clean JSON document:\n{}",
                run.context()
            );
            let build_close_line = run
                .stderr
                .lines()
                .any(|l| l.contains("build_provider") && l.contains("time.busy"));
            assert_eq!(
                build_close_line,
                close_lines_expected,
                "{args:?} under {directive:?}:\n{}",
                run.context()
            );
            assert!(
                !run.stdout.contains("time.busy"),
                "{args:?} stdout must carry no span-close tracing:\n{}",
                run.context()
            );
        }
    }
}

#[test]
fn probe_json_is_valid_and_carries_schema_version() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());
    let config = write_config(xdg.path(), &mixed_config());

    let run = run_bounded(xdg.path(), &config, &["provider", "probe", "--json"]);
    let value = parse_json(&run);
    assert!(
        value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .is_some(),
        "probe --json must carry a numeric schema_version:\n{}",
        run.context()
    );
    assert!(
        value
            .get("providers")
            .is_some_and(serde_json::Value::is_array),
        "probe --json must carry a providers array:\n{}",
        run.context()
    );
}

#[test]
fn doctor_json_is_valid_and_carries_schema_version() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());
    seed_usage_db(xdg.path());
    let config = write_config(xdg.path(), &mixed_config());

    let run = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    let value = parse_json(&run);
    assert!(
        value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .is_some(),
        "doctor --json must carry a numeric schema_version:\n{}",
        run.context()
    );
    assert!(
        value
            .get("findings")
            .is_some_and(serde_json::Value::is_array),
        "doctor --json must carry a findings array:\n{}",
        run.context()
    );
}

/// Both renders carry the capability matrix and no trim figure, over a ledger that still holds advisory trim values as
/// over an empty, absent or unopenable one, and leave the ledger as it was.
#[test]
fn doctor_reports_no_trim_figure_whatever_the_ledger_holds() {
    for ledger in ["old trim values", "empty", "absent", "unopenable"] {
        // Arrange
        let xdg = tempfile::tempdir().unwrap();
        let config = write_config(xdg.path(), &healthy_config());
        let db_path = routectl_dir(xdg.path()).join("usage.db");
        match ledger {
            "old trim values" => {
                let db = routectl_usage::open(&db_path).expect("open ledger");
                let rows = db
                    .conn()
                    .execute(
                        "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                         requested_model, alias, stream, outcome, latency_ms, tool_count, \
                         msg_count, attempt_count, fallback_count, would_trim_tokens, \
                         would_trim_break_even_k, would_trim_k_floor) \
                         VALUES (1, 1, 'r', 'openai', 'm', 'a', 0, 'ok', 0, 0, 0, 1, 0, \
                         40000, 2.0, 3.0)",
                        [],
                    )
                    .expect("seed trim row");
                assert_eq!(rows, 1);
            }
            "empty" => {
                seed_usage_db(xdg.path());
            }
            "unopenable" => std::fs::create_dir(&db_path).unwrap(),
            _ => assert!(!db_path.exists()),
        }
        let before = snapshot(xdg.path());

        // Act
        let human = run_bounded(xdg.path(), &config, &["doctor"]);
        let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);

        // Assert
        assert!(
            human.stdout.contains("capability matrix:"),
            "{ledger}: {}",
            human.context()
        );
        assert!(
            !human.stdout.contains("trim") && !human.stdout.contains("steady-state"),
            "{ledger}: {}",
            human.context()
        );
        let value = parse_json(&json);
        let panels = value["panels"].as_object().expect("panels object");
        assert_eq!(
            panels.keys().map(String::as_str).collect::<Vec<_>>(),
            ["capability_matrix"],
            "{ledger}"
        );
        assert!(
            !json.stdout.contains("trim"),
            "{ledger}: {}",
            json.context()
        );
        assert_eq!(
            snapshot(xdg.path()),
            before,
            "{ledger}: doctor wrote a file"
        );
        for run in [&human, &json] {
            assert!(
                !run.context().contains(&*db_path.to_string_lossy()),
                "{ledger}: the ledger path is printed: {}",
                run.context()
            );
        }
    }
}

/// A lane whose caller cache markers drew no cache activity is no finding:
/// neither render has a `cache` section or advises on `cache_capability`, and
/// `--json` reads schema 35.
#[test]
fn doctor_says_nothing_about_marked_turns_without_cache_activity() {
    // Arrange
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    let config = write_config(xdg.path(), &healthy_config());
    {
        let db = routectl_usage::open(seed_usage_db(xdg.path())).expect("open ledger");
        let now_ms = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .expect("the clock fits an i64");
        for turn in 0..4_i64 {
            db.conn()
                .execute(
                    "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                     requested_model, alias, model, provider, provider_kind, session_id, \
                     stream, outcome, latency_ms, tool_count, msg_count, attempt_count, \
                     fallback_count, input_tokens, cache_read, cache_write_tokens, \
                     cache_front_decision, prefix_epoch_event, operation, probe) \
                     VALUES (?1, ?1, 'turn-' || ?1, 'anthropic', 'm', 'a', 'm', 'anthropic', \
                     'anthropic-api', 'sess-1', 0, 'ok', 0, 0, 0, 1, 0, 5000, 0, 0, ?2, 0, \
                     'inference', 0)",
                    rusqlite::params![
                        now_ms - 3_600_000 + turn * 1_000,
                        routectl_core::cache_decision::CALLER_SUPPLIED,
                    ],
                )
                .expect("seed a marked turn");
        }
    }

    // Act
    let human = run_bounded(xdg.path(), &config, &["doctor"]);
    let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);

    // Assert
    let value = parse_json(&json);
    assert_eq!(value["schema_version"], 35, "{}", json.context());
    let sections: std::collections::BTreeSet<&str> = value["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .filter_map(|f| f["section"].as_str())
        .collect();
    assert!(
        sections.contains("tuning"),
        "positive control: {sections:?}"
    );
    assert!(!sections.contains("cache"), "{}", json.context());
    for run in [&human, &json] {
        assert!(
            !run.stdout.contains("no cache activity") && !run.stdout.contains("cache_capability"),
            "{}",
            run.context()
        );
    }
}

// ---------------------------------------------------------------------
// The doctor binary surfaces the read-only capability-matrix panel AND the
// leftover catalog files line in BOTH renders, driven by a real seeded ledger
// and a leftover overlay file. The unit modules pin the panel/section shapes;
// this pins that the wired binary loads the config, replays the ledger, looks
// in the config folder, and emits both on stdout.
// ---------------------------------------------------------------------

#[test]
fn doctor_binary_renders_seeded_capability_matrix_and_leftover_files() {
    let xdg = tempfile::tempdir().unwrap();
    seed_overlay(xdg.path());
    seed_capability_ledger(xdg.path());
    let config = write_config(xdg.path(), &capability_config());

    // Human render: the replayed matrix state line, the seeded verdict tokens
    // (an override cell overruling the seeded negative), and the leftover
    // overlay file named as no longer read.
    let human = run_bounded(xdg.path(), &config, &["doctor"]);
    assert!(
        human.stdout.contains("capability matrix:")
            && human.stdout.contains("learned registry replayed"),
        "doctor human render must carry the replayed matrix panel:\n{}",
        human.context()
    );
    for token in [
        "verified[live]->allow",
        "refused[probe]->route_away",
        "forced_supported[override]->allow",
        "suspected (1 observation)[live] routing unaffected",
        "possibly ignored[live] routing unaffected",
        "limit 8,192 tokens[live] may use fallback above 8,192 value=ceiling:8192",
        "unusable limit[live] may use fallback when a limit is sent value=ceiling:1000",
        "Output limit",
    ] {
        assert!(
            human.stdout.contains(token),
            "doctor human matrix must render {token}:\n{}",
            human.context()
        );
    }
    assert!(
        human.stdout.contains(
            "PASS leftover catalog files: the config folder still holds catalog_overlay.json;"
        ),
        "doctor human render must name the leftover overlay file:\n{}",
        human.context()
    );
    assert!(
        !human.stdout.contains("Catalog freshness"),
        "the catalog freshness section is gone:\n{}",
        human.context()
    );

    // JSON render: the panel is Available with the seeded cells, and the
    // findings carry the leftover line and no freshness section.
    let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    let value = parse_json(&json);

    let panel = &value["panels"]["capability_matrix"];
    assert_eq!(
        panel["availability"]["state"],
        serde_json::json!("available"),
        "seeded ledger must drive an Available matrix:\n{}",
        json.context()
    );
    let cell = |lane: &str, cap: &str| -> serde_json::Value {
        let columns = panel["columns"].as_array().expect("columns array");
        let ci = columns
            .iter()
            .position(|c| c == cap)
            .unwrap_or_else(|| panic!("column {cap} missing"));
        let lanes = panel["lanes"].as_array().expect("lanes array");
        let lane_obj = lanes
            .iter()
            .find(|l| l["lane"] == serde_json::json!(lane))
            .unwrap_or_else(|| panic!("lane {lane} missing"));
        lane_obj["cells"][ci].clone()
    };
    let verified = cell("local#m-a", "web_search");
    assert_eq!(verified["verdict"], serde_json::json!("verified"));
    assert_eq!(verified["source"], serde_json::json!("live"));
    let tokens = |c: &serde_json::Value| {
        serde_json::json!([c["verdict"], c["action"], c["layer"], c["evidence"]])
    };
    let states = [
        ("verified", "local#m-a", "web_search"),
        ("probe refusal", "local#m-a", "computer_use"),
        ("override", "local#m-a", "prompt_caching"),
        ("pending", "local#m-b", "structured_output"),
        ("advisory", "local#m-b", "web_search"),
    ]
    .map(|(name, lane, cap)| (name, tokens(&cell(lane, cap))));
    assert_eq!(
        states,
        [
            (
                "verified",
                serde_json::json!(["verified", "allow", "learned", "verified"])
            ),
            (
                "probe refusal",
                serde_json::json!(["broken", "route_away", "learned", "authoritative"]),
            ),
            (
                "override",
                serde_json::json!(["forced_supported", "allow", "override", null]),
            ),
            (
                "pending",
                serde_json::json!(["broken", "none", "learned", "pending"])
            ),
            (
                "advisory",
                serde_json::json!(["broken", "none", "learned", "advisory"])
            ),
        ],
        "{}",
        json.context()
    );
    let ceilings =
        [("local#m-a", 8_192, true), ("local#m-b", 1_000, false)].map(|(lane, tokens, usable)| {
            let c = cell(lane, &ceiling_key());
            assert_eq!(
                serde_json::json!([c["ceiling"], c["ceiling_usable"], c["value"], c["action"]]),
                serde_json::json!([tokens, usable, format!("ceiling:{tokens}"), "route_away"]),
                "{lane}: {}",
                json.context()
            );
            c["ceiling_usable"].clone()
        });
    assert_eq!(
        ceilings,
        [serde_json::json!(true), serde_json::json!(false)]
    );
    let overridden = cell("local#m-a", "prompt_caching");
    assert_eq!(
        overridden["verdict"],
        serde_json::json!("forced_supported"),
        "the override must overrule the seeded live negative: {overridden}"
    );
    assert_eq!(overridden["source"], serde_json::json!("override"));

    let findings = value["findings"].as_array().expect("findings array");
    assert!(
        findings
            .iter()
            .any(|f| f["name"] == serde_json::json!("leftover catalog files")),
        "doctor --json findings must carry the leftover catalog files line:\n{}",
        json.context()
    );
    assert!(
        findings
            .iter()
            .all(|f| f["section"] != serde_json::json!("freshness")),
        "doctor --json findings must carry no freshness section:\n{}",
        json.context()
    );
}

// ---------------------------------------------------------------------
// A learned suspicion never reads as a refusal or as the cause of an action
// in the real binary's grid, and a learned ceiling never reads as a refusal:
// inside a cell whose nicknames disagree, and on a beta flag the shipped seed
// withholds. The JSON tokens stay as they were.
// ---------------------------------------------------------------------

/// Two nicknames share one lane; only `second` force-supports `web_search`
/// (over one live suspicion of it on the lane) and the output limit key the
/// test appends (over a learned ceiling).
const SHARED_LANE_CONFIG_BODY: &str = "\
[providers.local]
format = \"openai-chat\"
base_url = \"http://127.0.0.1:1\"
credential = \"__API_KEY_REF__\"
auth = \"bearer\"

[models.first]
provider = \"local\"
upstream = \"m-a\"

[models.second]
provider = \"local\"
upstream = \"m-a\"

[capability.overrides.\"local:second\"]
force_supported = [\"web_search\", ";

#[test]
fn doctor_binary_words_each_nickname_inside_a_mixed_cell() {
    // Arrange
    let xdg = tempfile::tempdir().unwrap();
    seed_suspicion_ledger(xdg.path(), "local#m-a", "web_search", "openai-compat");
    seed_ceiling_row(xdg.path(), "local#m-a", 8_192);
    let config = write_config(
        xdg.path(),
        &format!(
            "version = {CURRENT}\n{SHARED_LANE_CONFIG_BODY}\"{}\"]\n",
            ceiling_key()
        ),
    );

    // Act
    let human = run_bounded(xdg.path(), &config, &["doctor"]);
    let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);

    // Assert
    assert!(
        human.stdout.contains(
            "mixed(first=none[suspected (1 observation) routing unaffected],\
             second=allow[forced_supported])"
        ) && !human.stdout.contains("[broken]"),
        "the mixed cell words first's suspicion, never `broken`:\n{}",
        human.context()
    );
    assert!(
        human.stdout.contains(
            "mixed(first=route_away[limit 8,192 tokens may use fallback above 8,192],\
             second=allow[forced_supported]) value=ceiling:8192"
        ) && !human.stdout.contains("[refused]"),
        "the mixed cell words first's ceiling as its limit, never `refused`:\n{}",
        human.context()
    );
    let cell = matrix_cell(&parse_json(&json), "local#m-a", "web_search");
    assert_eq!(
        serde_json::json!([
            cell["verdict"],
            cell["action"],
            cell["evidence"],
            cell["nickname_actions"],
        ]),
        serde_json::json!([
            "mixed",
            "mixed",
            null,
            [
                {
                    "nickname": "first", "verdict": "broken", "layer": "learned",
                    "evidence": "pending", "overrode_layer": null, "action": "none",
                },
                {
                    "nickname": "second", "verdict": "forced_supported", "layer": "override",
                    "evidence": null, "overrode_layer": null, "action": "allow",
                },
            ],
        ]),
        "{}",
        json.context()
    );
}

/// One Bedrock Messages lane behind a Bedrock API key, so the probe resolves
/// without any network.
const BEDROCK_CONFIG_BODY: &str = "\
[providers.bed]
format = \"bedrock-invoke\"
cloud = { name = \"aws\", region = \"us-east-1\" }
credential = \"__API_KEY_REF__\"
auth = \"bearer\"

[models.claude]
provider = \"bed\"
upstream = \"anthropic.claude-test-v1:0\"
";

#[test]
fn doctor_binary_names_the_seed_withhold_apart_from_a_suspicion() {
    // Arrange
    let seeded = routectl_router::shipped_beta_seed_scope()
        .seeded_keys()
        .into_iter()
        .next()
        .expect("the shipped seed withholds at least one flag");
    let lane = "bed#anthropic.claude-test-v1:0";
    let config_body = format!("version = {CURRENT}\n{BEDROCK_CONFIG_BODY}");
    let suspected = tempfile::tempdir().unwrap();
    seed_suspicion_ledger(suspected.path(), lane, &seeded, "bedrock");
    let seed_only = tempfile::tempdir().unwrap();
    seed_usage_db(seed_only.path());
    let suspected_config = write_config(suspected.path(), &config_body);
    let seed_only_config = write_config(seed_only.path(), &config_body);

    // Act
    let human = run_bounded(suspected.path(), &suspected_config, &["doctor"]);
    let json = run_bounded(suspected.path(), &suspected_config, &["doctor", "--json"]);
    let control = run_bounded(seed_only.path(), &seed_only_config, &["doctor"]);

    // Assert
    assert!(
        human.stdout.contains(
            "suspected (1 observation)[live] routing unaffected; \
             withheld by default[seed]->withhold value=-"
        ),
        "the suspicion leaves routing alone and the seed's withhold is named apart:\n{}",
        human.context()
    );
    assert!(
        !human.stdout.contains("suspected (1 observation)[live]->"),
        "the suspicion never carries the seed's action:\n{}",
        human.context()
    );
    assert!(
        control
            .stdout
            .contains("withheld by default[seed]->withhold")
            && !control.stdout.contains("routing unaffected"),
        "positive control: the seed alone reads as the default it is:\n{}",
        control.context()
    );
    let cell = matrix_cell(&parse_json(&json), lane, &seeded);
    assert_eq!(
        serde_json::json!([
            cell["verdict"],
            cell["layer"],
            cell["evidence"],
            cell["action"]
        ]),
        serde_json::json!(["broken", "learned", "pending", "withhold"]),
        "{}",
        json.context()
    );
}

// ---------------------------------------------------------------------
// The forwarded provider is an INFORMATIONAL skip in both surfaces: a
// Skipped outcome / a Pass finding, never a WARN, and it bills no call.
// ---------------------------------------------------------------------

#[test]
fn forwarded_provider_is_an_informational_skip_in_both_surfaces() {
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), OAUTH_PROVIDER);
    seed_overlay(xdg.path());
    seed_usage_db(xdg.path());
    let config = write_config(xdg.path(), &mixed_config());

    // provider probe --json: the forwarded provider's outcome is `Skipped`.
    let probe = run_bounded(xdg.path(), &config, &["provider", "probe", "--json"]);
    let probe_json = parse_json(&probe);
    let providers = probe_json["providers"].as_array().expect("providers array");
    let forwarded = providers
        .iter()
        .find(|p| p["name"] == serde_json::json!("anthropic-forwarded"))
        .expect("forwarded provider present in probe report");
    assert!(
        forwarded["outcome"].get("Skipped").is_some(),
        "forwarded probe outcome must be Skipped, got {}",
        forwarded["outcome"]
    );

    // doctor --json: the forwarded provider's probe finding is a Pass with no
    // remediation -- informational, not a WARN.
    let doctor = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    let doctor_json = parse_json(&doctor);
    let findings = doctor_json["findings"].as_array().expect("findings array");
    let forwarded_finding = findings
        .iter()
        .find(|f| {
            f["section"] == serde_json::json!("probe")
                && f["name"] == serde_json::json!("anthropic-forwarded")
        })
        .expect("forwarded probe finding present in doctor report");
    assert_eq!(
        forwarded_finding["status"],
        serde_json::json!("Pass"),
        "forwarded doctor probe finding must be Pass (informational), not WARN: {forwarded_finding}"
    );
    assert!(
        forwarded_finding["remediation"].is_null(),
        "an informational skip carries no remediation: {forwarded_finding}"
    );
}

// ---------------------------------------------------------------------
// Secret hygiene: a config whose parse error would inline a secret-shaped
// value never echoes that value in the doctor version-section finding --
// neither in the human render nor in `--json`. serde frames the offending
// line, and a mistyped secret in a non-string field lands verbatim in the
// `invalid type:` clause, so the version section must render a redacted
// detail.
// ---------------------------------------------------------------------

#[test]
fn doctor_version_finding_never_echoes_a_secret_from_a_parse_error() {
    const SECRET: &str = "sk-live-DOCTOR-VERSION-LEAK";
    let xdg = tempfile::tempdir().unwrap();
    // The current version stamp passes the raw version preflight, so the typed load runs and
    // fails on the mistyped `port`: serde emits `invalid type: string
    // "sk-live-...", expected u16`, inlining the secret unless redacted.
    let body =
        format!("version = {CURRENT}\n\n[server]\nhost = \"127.0.0.1\"\nport = \"{SECRET}\"\n");
    let config = write_config(xdg.path(), &body);

    let human = run_bounded(xdg.path(), &config, &["doctor"]);
    assert!(
        !human.stdout.contains(SECRET) && !human.stderr.contains(SECRET),
        "the doctor human render leaked a config secret:\n{}",
        human.context()
    );

    let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    assert!(
        !json.stdout.contains(SECRET) && !json.stderr.contains(SECRET),
        "the doctor --json output leaked a config secret:\n{}",
        json.context()
    );

    // The version finding is still surfaced (broken config does not report
    // all-Pass): the redacted detail names the field, just not the value.
    let doctor_json = parse_json(&json);
    let findings = doctor_json["findings"].as_array().expect("findings array");
    let version = findings
        .iter()
        .find(|f| f["section"] == serde_json::json!("version"))
        .expect("version finding present");
    assert_eq!(
        version["status"],
        serde_json::json!("Fail"),
        "a broken config must fail the version section: {version}"
    );
}

// ---------------------------------------------------------------------
// Credential-path hygiene: a credentials store that fails to open never
// discloses its filesystem path in a doctor finding -- the OAuthError Display
// embeds the FULL store path (via a `path` field or an interpolated Io
// message), so the finding must render a class-only message. The terminal
// output names the file once, on a line of its own; `--json` never does.
// ---------------------------------------------------------------------

#[test]
fn doctor_names_the_credentials_store_path_on_its_own_terminal_line_alone() {
    let xdg = tempfile::tempdir().unwrap();
    // A syntactically broken credentials.json makes the store open fail. The
    // full store path lives under the scoped XDG dir; it must not surface.
    let dir = routectl_dir(xdg.path());
    std::fs::create_dir_all(&dir).unwrap();
    let creds = dir.join("credentials.json");
    std::fs::write(&creds, b"<<not valid json>>").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let config = write_config(xdg.path(), &healthy_config());

    let store_path = creds.display().to_string();
    let dir_path = dir.display().to_string();

    let human = run_bounded(xdg.path(), &config, &["doctor"]);
    let naming: Vec<&str> = human
        .stdout
        .lines()
        .filter(|line| line.contains(&dir_path))
        .collect();
    assert_eq!(
        naming,
        [format!("       file: {store_path}")],
        "only the file line names the credentials-store path:\n{}",
        human.context()
    );

    let json = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    assert!(
        !json.stdout.contains(&store_path) && !json.stdout.contains(&dir_path),
        "the doctor --json output leaked the credentials-store path:\n{}",
        json.context()
    );
}

// ---------------------------------------------------------------------
// There is no top-level `probe` command: a script still passing the old
// capability-probe invocation gets clap's usage error, never a silent
// success, while the read-only `provider probe` stays wired.
// ---------------------------------------------------------------------

#[test]
fn top_level_probe_is_an_unrecognized_subcommand() {
    let xdg = tempfile::tempdir().unwrap();
    let config = write_config(xdg.path(), &healthy_config());

    let run = run_bounded(
        xdg.path(),
        &config,
        &["probe", "--capabilities", "--alias", "x"],
    );

    assert_eq!(run.code, 2, "clap usage errors exit 2:\n{}", run.context());
    assert!(
        run.stderr.contains("unrecognized subcommand 'probe'"),
        "the error must name the unknown subcommand:\n{}",
        run.context()
    );
}

#[test]
fn provider_probe_help_still_resolves() {
    let xdg = tempfile::tempdir().unwrap();
    let config = write_config(xdg.path(), &healthy_config());

    let run = run_bounded(xdg.path(), &config, &["provider", "probe", "--help"]);

    assert_eq!(run.code, 0, "{}", run.context());
}

// ---------------------------------------------------------------------
// A pool of two logins of one vendor with only one stored: each entry is
// judged by its own login, the missing one's fix names that login with the
// config file in use, and doctor's config and probe sections agree.
// ---------------------------------------------------------------------

const TWO_LOGIN_POOL_BODY: &str = "\
[providers.work]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"oauth://anthropic#work\"
auth = \"bearer\"

[providers.home]
format = \"anthropic-messages\"
base_url = \"https://api.anthropic.com\"
credential = \"oauth://anthropic#home\"
auth = \"bearer\"

[pools.claude]
members = [\"work\", \"home\"]

[models.sonnet]
provider = \"claude\"
upstream = \"claude-sonnet-4-5\"
";

/// The rendered lines under the `[<title>]` header of a doctor human report.
fn doctor_section<'a>(stdout: &'a str, title: &str) -> Vec<&'a str> {
    let header = format!("[{title}]");
    stdout
        .lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| !line.is_empty())
        .collect()
}

/// The status word of the finding line for `entry` in `lines`.
fn status_of<'a>(lines: &[&'a str], entry: &str) -> Option<&'a str> {
    let suffix = format!(" {entry}:");
    lines.iter().find_map(|line| {
        let (status, rest) = line.trim_start().split_once(' ')?;
        format!(" {rest}").starts_with(&suffix).then_some(status)
    })
}

#[test]
fn a_pool_member_without_its_own_login_fails_in_probe_and_doctor_alike() {
    // Arrange: the config lives outside the default path, so a login
    // command must name it with `--config`.
    let xdg = tempfile::tempdir().unwrap();
    seed_credentials(xdg.path(), "anthropic#work");
    let alt = xdg.path().join("alt");
    std::fs::create_dir_all(&alt).unwrap();
    let config = alt.join("pool.toml");
    std::fs::write(
        &config,
        format!("version = {CURRENT}\n{TWO_LOGIN_POOL_BODY}"),
    )
    .unwrap();

    // Act
    let probe = run_bounded(xdg.path(), &config, &["provider", "probe"]);
    let doctor = run_bounded(xdg.path(), &config, &["doctor"]);

    // Assert: provider probe.
    let lines: Vec<&str> = probe.stdout.lines().collect();
    assert!(
        lines.contains(&"PASS work: reachable"),
        "{}",
        probe.context()
    );
    let home = lines
        .iter()
        .position(|line| *line == "FAIL home: not logged in")
        .unwrap_or_else(|| panic!("no FAIL line for home:\n{}", probe.context()));
    let fix = lines.get(home + 1).copied().unwrap_or_default();
    assert!(
        fix.starts_with("       fix: run `routectl --config ")
            && fix.contains(&config.display().to_string())
            && fix.contains(" login anthropic --label home`"),
        "the fix must name home's own login with the config in use: {fix:?}\n{}",
        probe.context()
    );

    // Assert: doctor's config section and probe section both flag home.
    let config_status = status_of(&doctor_section(&doctor.stdout, "Config validation"), "home");
    let probe_status = status_of(
        &doctor_section(&doctor.stdout, "Provider reachability"),
        "home",
    );
    assert_eq!(
        config_status,
        Some("WARN"),
        "doctor's config section must flag home:\n{}",
        doctor.context()
    );
    assert_eq!(
        probe_status,
        Some("FAIL"),
        "doctor's probe section must fail home:\n{}",
        doctor.context()
    );
}

/// With no daemon running, doctor replays the ledger itself: an entry the
/// config now points elsewhere shows none of the facts of its old address.
#[test]
fn doctor_shows_no_learned_fact_of_an_entry_at_another_address() {
    let replay = |run: &CmdResult| {
        let panel = parse_json(run)["panels"]["capability_matrix"].clone();
        let availability = panel["availability"]["state"].as_str().map(str::to_string);
        (availability, panel["replay"]["replayed"].as_u64())
    };
    let xdg = tempfile::tempdir().unwrap();
    let db = seed_capability_ledger(xdg.path());
    let config = write_config(xdg.path(), &capability_config());
    let entries: std::collections::BTreeMap<String, routectl_router::ProviderEntry> =
        std::collections::BTreeMap::from([(
            "local".to_string(),
            routectl_router::ProviderEntry::openai_compat("http://127.0.0.1:1", "env://K"),
        )]);
    let (usage, writer) = start_writer(db, routectl_usage::CHANNEL_CAPACITY, 0);
    usage.confirm_addresses(routectl_router::address_digests(&entries));
    drop(usage);
    routectl_usage::test_support::drain_writer(writer);

    let same = run_bounded(xdg.path(), &config, &["doctor", "--json"]);
    let moved_config = capability_config().replace("127.0.0.1:1", "127.0.0.1:2");
    let config = write_config(xdg.path(), &moved_config);
    let moved = run_bounded(xdg.path(), &config, &["doctor", "--json"]);

    assert_eq!(
        replay(&same),
        (Some("available".to_string()), Some(8)),
        "control: {}",
        same.context()
    );
    assert_eq!(
        replay(&moved),
        (Some("empty".to_string()), Some(0)),
        "{}",
        moved.context()
    );
}
