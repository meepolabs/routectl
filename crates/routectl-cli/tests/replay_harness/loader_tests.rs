use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};
use tempfile::tempdir;

use crate::common::replay::{
    loader::{
        EGRESS_BODY, EGRESS_HEADERS, FIXTURE_SCHEMA_VERSION, INGRESS_BODY, META_JSON,
        OUTGOING_BODY, ReplayError, UPSTREAM_BODY, UPSTREAM_HEADERS, default_schema_version,
        discover_driver_fixtures, discover_fixtures, load_fixture, truncation_marker,
    },
    plant::{current_meta, plant_driver_case, plant_fixture, write_required_files},
};

fn write_headers_file(path: PathBuf) {
    fs::write(
        path,
        serde_json::to_vec(&json!([["content-type", "application/json"]])).unwrap(),
    )
    .unwrap();
}

/// Which of the two files of one optional response slot exist on
/// disk. All four combinations are legal: a stream capture has
/// headers with no body.
#[derive(Clone, Copy)]
struct Present {
    body: bool,
    headers: bool,
}

const BOTH: Present = Present {
    body: true,
    headers: true,
};
const NEITHER: Present = Present {
    body: false,
    headers: false,
};
const HEADERS_ONLY: Present = Present {
    body: false,
    headers: true,
};
const BODY_ONLY: Present = Present {
    body: true,
    headers: false,
};

fn write_fixture(dir: &Path, upstream: Present, egress: Present) {
    write_required_files(dir, &current_meta());
    if upstream.body {
        fs::write(dir.join(UPSTREAM_BODY), b"{\"id\":\"u\"}").unwrap();
    }
    if upstream.headers {
        write_headers_file(dir.join(UPSTREAM_HEADERS));
    }
    if egress.body {
        fs::write(dir.join(EGRESS_BODY), b"{\"id\":\"e\"}").unwrap();
    }
    if egress.headers {
        write_headers_file(dir.join(EGRESS_HEADERS));
    }
}

#[test]
fn loader_round_trips_minimal_fixture() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, BOTH, BOTH);

    let f = load_fixture(&dir).unwrap();
    assert_eq!(f.name, "scenario");
    assert_eq!(f.meta.provider_kind, "anthropic");
    assert!(!f.meta.stream);
    assert_eq!(f.ingress_request, json!({"model": "x"}));
    assert_eq!(f.outgoing_request, json!({"model": "y"}));
    assert_eq!(f.ingress_request_headers.len(), 1);
    assert_eq!(f.upstream_response_bytes, b"{\"id\":\"u\"}");
    assert_eq!(f.upstream_response_headers.len(), 1);
    assert_eq!(f.egress_response_bytes, b"{\"id\":\"e\"}");
    assert_eq!(f.egress_response_headers.len(), 1);
}

#[test]
fn loader_reads_case_lane_client_and_config_sha_from_meta() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, BOTH, BOTH);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.lane, "anthropic-api");
    assert_eq!(f.meta.case_id, "smoke");
    assert_eq!(f.meta.config_sha, "abc123");
    assert_eq!(f.meta.client.name, "claude-code");
    assert_eq!(f.meta.client.version, "2.1.167");
    assert_eq!(f.meta.client.connection_mode, "base-url");
}

/// `ingress_kind` is what a downstream consumer dispatches the
/// ingress adapter on, and the rig has written it since before the
/// loader could read it -- so the value the rig emits must survive
/// the load verbatim, in `IngressAdapter::id()` spelling.
#[test]
fn loader_round_trips_the_rig_written_ingress_kind() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["ingress_kind"] = json!("openai-responses");
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.ingress_kind, "openai-responses");
}

/// The wire pattern is the one claim in `meta.json` that no other
/// file on disk carries, so a load that dropped it would leave the
/// fixture unable to say which shape it was captured for.
#[test]
fn loader_round_trips_the_wire_pattern_a_driver_case_claims() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["wire_pattern"] = json!("cache-breakpoints");
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.wire_pattern, "cache-breakpoints");
}

/// Paired negative for the round-trip above: the key is ADDITIVE, so
/// a fixture written before it existed must still load, with the
/// claim empty rather than the load refused.
#[test]
fn loader_accepts_a_fixture_with_no_wire_pattern_key() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    assert!(
        meta.as_object_mut()
            .unwrap()
            .remove("wire_pattern")
            .is_some(),
        "the planted meta must CARRY wire_pattern for its removal to be \
         the condition under test",
    );
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.wire_pattern, "");
    assert_eq!(f.meta.case_id, "smoke");
}

/// The driver-side version read survives the load. It is the ONE
/// statement about the client that the client does not control, so a
/// load that dropped it would leave the user-agent unchecked again --
/// which is the state this field exists to end.
#[test]
fn loader_round_trips_the_binary_side_client_version() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["client"]["binary_version"] = json!("2.1.246 (Claude Code)");
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.client.binary_version, "2.1.246 (Claude Code)");
    assert_eq!(f.meta.client.version, "2.1.167");
}

/// Paired negative for the round-trip above: the key is ADDITIVE, so a
/// fixture written before it existed loads with the binary-side value
/// EMPTY rather than refused -- and empty rather than backfilled from
/// the wire value, which would make the two unable to disagree.
#[test]
fn loader_accepts_a_fixture_with_no_binary_client_version_key() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    assert!(
        meta["client"]
            .as_object_mut()
            .unwrap()
            .remove("binary_version")
            .is_some(),
        "the planted meta must CARRY client.binary_version for its removal \
         to be the condition under test",
    );
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.client.binary_version, "");
    assert_eq!(f.meta.client.version, "2.1.167");
}

/// The three tokens a driver fixture's landing directory is keyed on
/// beyond its lane and case, plus the driver-script hash, survive the
/// load verbatim as the rig writes them.
#[test]
fn loader_round_trips_the_landing_key_fields_and_the_driver_script_hash() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["config_variant"] = json!("anthropic-api.front-proxy");
    meta["client_config_sha"] = json!("0123abcd");
    meta["client"]["driver"] = json!("claude-code-print");
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.config_variant, "anthropic-api.front-proxy");
    assert_eq!(f.meta.client_config_sha, "0123abcd");
    assert_eq!(f.meta.client.driver, "claude-code-print");
}

/// Paired negative for the round-trip above: all three keys are
/// ADDITIVE, so a fixture written before them loads with each value
/// empty rather than refused.
#[test]
fn loader_accepts_a_fixture_with_no_landing_key_fields() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    let top = meta.as_object_mut().unwrap();
    for key in ["config_variant", "client_config_sha"] {
        assert!(
            top.remove(key).is_some(),
            "the planted meta must CARRY `{key}` for its removal to be the \
             condition under test",
        );
    }
    assert!(
        meta["client"]
            .as_object_mut()
            .unwrap()
            .remove("driver")
            .is_some(),
        "the planted meta must CARRY client.driver for its removal to be \
         the condition under test",
    );
    write_required_files(&dir, &meta);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.config_variant, "");
    assert_eq!(f.meta.client_config_sha, "");
    assert_eq!(f.meta.client.driver, "");
    assert_eq!(f.meta.client.name, "claude-code");
}

#[test]
fn loader_accepts_upstream_and_egress_response_bodies_with_headers() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, BOTH, BOTH);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.upstream_response_bytes, b"{\"id\":\"u\"}");
    assert_eq!(f.upstream_response_headers.len(), 1);
    assert_eq!(f.egress_response_bytes, b"{\"id\":\"e\"}");
    assert_eq!(f.egress_response_headers.len(), 1);
}

/// The shape of a STREAM capture: response headers were logged, the
/// body arrived as SSE frames and was never logged as one JSON value.
/// This combination is what the deleted `has_*` flags rejected, and
/// it accounted for the overwhelming majority of the corpus.
#[test]
fn loader_accepts_response_headers_without_a_response_body() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, HEADERS_ONLY, HEADERS_ONLY);

    let f = load_fixture(&dir).unwrap();

    assert!(f.upstream_response_bytes.is_empty());
    assert_eq!(f.upstream_response_headers.len(), 1);
    assert!(f.egress_response_bytes.is_empty());
    assert_eq!(f.egress_response_headers.len(), 1);
}

/// A capture taken without `ROUTECTL_TRACE_HEADERS`: bodies logged,
/// no header lines to extract.
#[test]
fn loader_accepts_a_response_body_without_its_headers() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, BODY_ONLY, BODY_ONLY);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.upstream_response_bytes, b"{\"id\":\"u\"}");
    assert!(f.upstream_response_headers.is_empty());
    assert_eq!(f.egress_response_bytes, b"{\"id\":\"e\"}");
    assert!(f.egress_response_headers.is_empty());
}

#[test]
fn loader_accepts_a_fixture_with_no_optional_response_files() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);

    let f = load_fixture(&dir).unwrap();

    assert!(f.upstream_response_bytes.is_empty());
    assert!(f.upstream_response_headers.is_empty());
    assert!(f.egress_response_bytes.is_empty());
    assert!(f.egress_response_headers.is_empty());
}

#[test]
fn loader_accepts_a_fixture_at_the_current_schema_major() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, BOTH, BOTH);

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.schema_version, FIXTURE_SCHEMA_VERSION);
}

#[test]
fn loader_rejects_a_fixture_at_an_unknown_schema_major() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["schema_version"] = json!(FIXTURE_SCHEMA_VERSION + 1);
    write_required_files(&dir, &meta);

    let err = load_fixture(&dir).unwrap_err();

    match &err {
        ReplayError::UnsupportedSchemaVersion {
            found, supported, ..
        } => {
            assert_eq!(*found, FIXTURE_SCHEMA_VERSION + 1);
            assert_eq!(*supported, FIXTURE_SCHEMA_VERSION);
        }
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
}

/// Clause 2 of the compatibility rule, LOWER direction: the gate is
/// `!=`, not `>`. A fixture below the current major is a directory
/// shape this loader cannot read either, so half-loading it is the
/// same failure an unknown-higher major would cause. Weakening the
/// comparison to `>` -- the plausible "be liberal with old data"
/// edit -- turns this red, which is why the lower direction is
/// pinned at all.
#[test]
fn loader_rejects_a_fixture_below_the_current_schema_major() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["schema_version"] = json!(0);
    write_required_files(&dir, &meta);

    let err = load_fixture(&dir).unwrap_err();

    match &err {
        ReplayError::UnsupportedSchemaVersion {
            found, supported, ..
        } => {
            assert_eq!(*found, 0);
            assert_eq!(*supported, FIXTURE_SCHEMA_VERSION);
        }
        other => panic!("expected UnsupportedSchemaVersion, got {other:?}"),
    }
}

/// Clause 1 of the compatibility rule: adding an optional key is the
/// permitted evolution at a fixed major, which only holds because a
/// reader IGNORES keys it does not know. A checkout that writes a new
/// key must stay readable by a checkout built before it existed, so
/// `FixtureMeta` must never gain `deny_unknown_fields`.
#[test]
fn loader_accepts_a_fixture_whose_meta_carries_an_unknown_key() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let mut meta = current_meta();
    meta["a_key_this_loader_has_never_heard_of"] = json!({"nested": [1, 2, 3]});
    write_required_files(&dir, &meta);

    // Non-vacuity: prove the key reached disk. Without this the test
    // would also pass if the fixture writer silently dropped it, which
    // is tolerance of nothing.
    let on_disk: Value = serde_json::from_slice(&fs::read(dir.join(META_JSON)).unwrap()).unwrap();
    assert!(
        on_disk
            .get("a_key_this_loader_has_never_heard_of")
            .is_some(),
        "the unknown key must be present in the written meta.json, or this \
         test pins nothing: {on_disk}"
    );

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.schema_version, FIXTURE_SCHEMA_VERSION);
    assert_eq!(f.meta.provider_kind, "anthropic");
}

/// `default_schema_version()` must stay the LITERAL 1, never
/// `FIXTURE_SCHEMA_VERSION`. If it tracked the constant, bumping the
/// major would make every pre-versioning fixture in the unrecapturable
/// live-box corpus claim the NEW major and be half-loaded by a loader
/// built for a different directory shape -- instead of being refused
/// by `read_meta`'s gate, which exists to prevent exactly that.
#[test]
fn pre_versioning_default_major_is_a_literal_not_the_loader_constant() {
    assert_eq!(
        default_schema_version(),
        1,
        "a fixture with no `schema_version` key is major 1 as a historical \
         fact -- it predates the key. Returning FIXTURE_SCHEMA_VERSION here \
         makes the unrecapturable live-box corpus claim whatever major this \
         loader reads, so a future bump mis-reads it silently instead of \
         refusing it."
    );

    // The assert above is `1 == 1` while the constant is still 1, so it
    // documents intent without guarding it. This half is the guard: read
    // this function's own body out of the source and require the literal,
    // so reverting it to track FIXTURE_SCHEMA_VERSION fails TODAY rather
    // than on the day of the bump -- which is the day the unrecapturable
    // live-box corpus would be silently mis-read.
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/common/replay/loader.rs"),
    )
    .expect("this test file must be readable to guard its own constant");
    let body = src
        .split_once("const fn default_schema_version() -> u32 {")
        .expect("default_schema_version must exist with this exact signature")
        .1
        .split_once('}')
        .expect("its body must be brace-closed")
        .0;
    // Strip line comments first: the body's own comment EXPLAINS why it does
    // not use the constant, so a naive substring check fails on the
    // explanation rather than on the code.
    let code: String = body
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !code.contains("FIXTURE_SCHEMA_VERSION"),
        "default_schema_version's body names FIXTURE_SCHEMA_VERSION: it must \
         return the literal 1. Tracking the constant is the defect this test \
         exists to prevent, and an equality assertion cannot catch it until \
         the constant has already moved. Code was: {code:?}"
    );
    assert!(
        code.lines().any(|l| l.trim() == "1"),
        "default_schema_version's body does not contain the bare literal 1; \
         if the shape changed, update this guard deliberately. Code: {code:?}"
    );
}

/// `scripts/capture_fixtures.sh` carries a REPLICA of
/// `FIXTURE_SCHEMA_VERSION` -- it stamps the major into every
/// `meta.json` from shell, without linking against this crate. The two
/// were joined only by a comment, which is the drift class already
/// closed once for the scrub gate's credential rules: bump the Rust
/// constant alone and every subsequent capture is refused by every
/// loader; bump the shell one alone and the corpus loads under a wrong
/// major.
///
/// This test parses the assignment out of the script rather than
/// restating its value, so a hand-copied expectation cannot become a
/// third replica.
#[test]
fn capture_rig_schema_version_matches_the_loader_constant() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/capture_fixtures.sh")
        .canonicalize()
        .expect(
            "capture_fixtures.sh must exist: it is the only writer of the \
             fixture schema_version",
        );
    let source = fs::read_to_string(&script).expect("capture_fixtures.sh must be readable");

    // Take the shell assignment's right-hand side: `SCHEMA_VERSION=<n>`
    // up to the end of that line.
    let assignments: Vec<&str> = source
        .lines()
        .filter_map(|line| line.trim().strip_prefix("SCHEMA_VERSION="))
        .collect();

    assert_eq!(
        assignments.len(),
        1,
        "found {} `SCHEMA_VERSION=` assignments in {} -- the parse broke or \
         the rig grew a second writer of the major, and a silently-empty \
         match would make this weld vacuous",
        assignments.len(),
        script.display()
    );

    let shell_version: u32 = assignments[0].trim().parse().unwrap_or_else(|e| {
        panic!(
            "`SCHEMA_VERSION={}` in {} is not an integer major ({e}) -- keep it \
             in step with FIXTURE_SCHEMA_VERSION",
            assignments[0],
            script.display()
        )
    });

    assert_eq!(
        shell_version,
        FIXTURE_SCHEMA_VERSION,
        "{} writes schema_version {} into every meta.json, but this loader \
         reads major {} and refuses any other value. Keep the two in step: \
         bumping one alone either refuses every new capture or loads the \
         corpus under a wrong major.",
        script.display(),
        shell_version,
        FIXTURE_SCHEMA_VERSION
    );
}

/// The tolerance decision documented on `FixtureMeta`: a capture
/// taken before the schema settled still loads, with the added
/// fields empty, because the corpus cannot be recaptured.
#[test]
fn loader_accepts_a_pre_versioning_fixture_with_the_new_fields_empty() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    let meta = json!({
        "provider_kind": "anthropic",
        "ingress_kind": "anthropic",
        "stream": true,
        "model": "claude-sonnet-4-5",
    });
    write_required_files(&dir, &meta);
    write_headers_file(dir.join(UPSTREAM_HEADERS));

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.meta.schema_version, FIXTURE_SCHEMA_VERSION);
    assert_eq!(f.meta.lane, "");
    assert_eq!(f.meta.case_id, "");
    assert_eq!(f.meta.config_sha, "");
    assert_eq!(f.meta.wire_pattern, "");
    assert_eq!(f.meta.config_variant, "");
    assert_eq!(f.meta.client_config_sha, "");
    assert_eq!(f.meta.client.name, "");
    assert_eq!(f.meta.client.driver, "");
    assert_eq!(f.upstream_response_headers.len(), 1);
}

#[test]
fn loader_errors_when_required_file_missing() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    fs::remove_file(dir.join(OUTGOING_BODY)).unwrap();

    let err = load_fixture(&dir).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains(OUTGOING_BODY),
        "error did not name the missing file: {msg}"
    );
}

#[test]
fn discover_fixtures_sorts_by_directory_name() {
    let tmp = tempdir().unwrap();
    for name in ["zeta_scenario", "alpha_scenario", "mu_scenario"] {
        let dir = tmp.path().join(name);
        fs::create_dir(&dir).unwrap();
        write_fixture(&dir, NEITHER, NEITHER);
    }
    // Add a dotfile and a README that must be skipped.
    fs::write(tmp.path().join(".gitkeep"), b"").unwrap();
    fs::write(tmp.path().join("README.md"), b"# notes").unwrap();

    let loaded = discover_fixtures(tmp.path()).unwrap();
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["alpha_scenario", "mu_scenario", "zeta_scenario"]
    );
    assert_eq!(loaded.skipped, 0);
}

#[test]
fn discover_fixtures_skips_unloadable_fixture() {
    let tmp = tempdir().unwrap();
    // Two well-formed fixtures plus one whose required outgoing body
    // is missing -- the bad one must be skipped, not abort the walk.
    for name in ["good_a", "good_b"] {
        let dir = tmp.path().join(name);
        fs::create_dir(&dir).unwrap();
        write_fixture(&dir, NEITHER, NEITHER);
    }
    let bad = tmp.path().join("bad_scenario");
    fs::create_dir(&bad).unwrap();
    write_fixture(&bad, NEITHER, NEITHER);
    fs::remove_file(bad.join(OUTGOING_BODY)).unwrap();

    let loaded = discover_fixtures(tmp.path()).unwrap();
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["good_a", "good_b"]);
    assert_eq!(loaded.skipped, 1);
}

#[test]
fn discover_fixtures_skips_fixture_with_malformed_body_json() {
    // Arrange: one well-formed fixture and one whose required body
    // JSON is truncated mid-string with a bare trailing backslash --
    // mirrors the journald LineMax truncation that left most of the
    // real corpus unparseable (serde reports `invalid escape` /
    // unexpected EOF).
    let tmp = tempdir().unwrap();
    let good = tmp.path().join("good_scenario");
    fs::create_dir(&good).unwrap();
    write_fixture(&good, NEITHER, NEITHER);

    let bad = tmp.path().join("truncated_scenario");
    fs::create_dir(&bad).unwrap();
    write_fixture(&bad, NEITHER, NEITHER);
    // Overwrite the outgoing body with a truncated JSON string.
    fs::write(bad.join(OUTGOING_BODY), b"{\"model\": \"y\\").unwrap();

    // Act
    let loaded = discover_fixtures(tmp.path()).unwrap();

    // Assert: the good fixture loads, the malformed one is skipped
    // (not panicked / not erroring the whole load) and the skip is
    // reflected in the count.
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["good_scenario"]);
    assert_eq!(loaded.fixtures.len(), 1);
    assert_eq!(loaded.skipped, 1);
}

/// A body the trace body cap clipped: a JSON prefix with
/// `truncate_json_for_log`'s marker appended. Written byte-for-byte
/// as that function emits it.
fn cap_clipped_body(cap: usize) -> Vec<u8> {
    format!("{{\"model\":\"claude-sonnet-4-5\",\"messages\":[{{\"role\":\"user\",\"content\":\"hel... [truncated at {cap} bytes]")
        .into_bytes()
}

/// A body whose PROMPT TEXT talks about truncation. The load-bearing
/// part is the phrase `which was truncated at 27748 chars`, the shape
/// carried by 12 of the 250 live-box fixtures -- all valid, complete
/// JSON. The surrounding sentence is SYNTHESIZED, not excerpted: a
/// verbatim excerpt of a captured body would commit the very content
/// this loader's two-root split exists to keep out of the repo.
fn body_mentioning_truncation_in_prompt_text() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "claude-sonnet-4-5",
        "messages": [{
            "role": "user",
            "content": "The upstream summary (which was truncated at 27748 chars) \
                        is the one to use, not the full transcript.",
        }],
    }))
    .unwrap()
}

#[test]
fn loader_refuses_a_body_carrying_the_trace_truncation_marker() {
    // Arrange
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    fs::write(dir.join(OUTGOING_BODY), cap_clipped_body(16384)).unwrap();

    // Act
    let err = load_fixture(&dir).unwrap_err();

    // Assert: refused AS TRUNCATION (not as a JSON parse error), and
    // the error names the offending file plus the marker it found.
    match &err {
        ReplayError::TruncatedBody { path, marker } => {
            assert!(
                path.contains(OUTGOING_BODY),
                "error did not name the file: {path}"
            );
            assert_eq!(marker, "... [truncated at 16384 bytes]");
        }
        other => panic!("expected TruncatedBody, got {other:?}"),
    }
}

/// POSITIVE CONTROL for the test above, and the reason the detector
/// matches the full anchored marker rather than the bare phrase
/// `truncated at`. On the live-box corpus at 250 fixtures the bare
/// phrase matches 12 files -- all legitimate prompt content, all
/// valid JSON -- while the full marker matches 0. A bare-phrase
/// detector would refuse those 12 healthy fixtures.
#[test]
fn loader_accepts_a_body_whose_prompt_text_contains_the_phrase_truncated_at() {
    // Arrange
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    let body = body_mentioning_truncation_in_prompt_text();
    assert!(
        String::from_utf8_lossy(&body).contains("truncated at"),
        "fixture does not carry the phrase the detector must NOT match",
    );
    fs::write(dir.join(OUTGOING_BODY), &body).unwrap();

    // Act
    let f = load_fixture(&dir).unwrap();

    // Assert
    assert_eq!(f.name, "scenario");
    assert_eq!(f.outgoing_request["model"], json!("claude-sonnet-4-5"));
}

/// The marker is refused wherever it lands, including a response
/// half whose bytes are never JSON-parsed -- so an SSE capture
/// clipped by the cap cannot slip through unparsed.
#[test]
fn loader_refuses_a_truncated_optional_response_body() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    fs::write(dir.join(UPSTREAM_BODY), cap_clipped_body(1048576)).unwrap();

    let err = load_fixture(&dir).unwrap_err();

    match &err {
        ReplayError::TruncatedBody { path, marker } => {
            assert!(
                path.contains(UPSTREAM_BODY),
                "error did not name the file: {path}"
            );
            assert_eq!(marker, "... [truncated at 1048576 bytes]");
        }
        other => panic!("expected TruncatedBody, got {other:?}"),
    }
}

/// Refusal flows through the existing skip-and-count path, so one
/// clipped fixture never blinds the run to the rest of the corpus.
#[test]
fn discover_fixtures_counts_a_truncated_fixture_as_skipped() {
    // Arrange
    let tmp = tempdir().unwrap();
    for name in ["good_a", "good_b"] {
        let dir = tmp.path().join(name);
        fs::create_dir(&dir).unwrap();
        write_fixture(&dir, NEITHER, NEITHER);
    }
    let clipped = tmp.path().join("clipped_scenario");
    fs::create_dir(&clipped).unwrap();
    write_fixture(&clipped, NEITHER, NEITHER);
    fs::write(clipped.join(INGRESS_BODY), cap_clipped_body(16384)).unwrap();

    // Act
    let loaded = discover_fixtures(tmp.path()).unwrap();

    // Assert
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["good_a", "good_b"]);
    assert_eq!(loaded.skipped, 1);
}

/// The detector is anchored to the END of the file: the marker can
/// only be appended there, and a body quoting it mid-prompt is a
/// complete body.
#[test]
fn loader_accepts_a_body_quoting_the_marker_inside_prompt_content() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    fs::write(
        dir.join(OUTGOING_BODY),
        serde_json::to_vec(&json!({
            "model": "claude-sonnet-4-5",
            "messages": [{
                "role": "user",
                "content": "the log line ended with ... [truncated at 16384 bytes] \
                            so raise the cap",
            }],
        }))
        .unwrap(),
    )
    .unwrap();

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.outgoing_request["model"], json!("claude-sonnet-4-5"));
}

/// Trailing whitespace / a trailing newline must not hide the
/// marker, since a shell redirect commonly appends one.
#[test]
fn loader_refuses_a_truncated_body_with_a_trailing_newline() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    let mut body = cap_clipped_body(16384);
    body.extend_from_slice(b"\n");
    fs::write(dir.join(OUTGOING_BODY), &body).unwrap();

    let err = load_fixture(&dir).unwrap_err();

    assert!(
        matches!(err, ReplayError::TruncatedBody { .. }),
        "expected TruncatedBody, got {err:?}",
    );
}

/// The cap must be DECIMAL DIGITS, not arbitrary text: a tail that
/// is marker-shaped but carries no number is not routectl's marker.
///
/// The body is written RAW, ending in the digitless tail. Routing
/// this through `serde_json::to_vec` instead would put the tail
/// inside a string value, so the file would end `bytes]"}` and the
/// end-anchor alone would decide the outcome -- the digits branch
/// would never be reached and deleting its guard would not fail this
/// test. Asserted against `truncation_marker` directly so the
/// verdict is the detector's, not a downstream parse error's.
#[test]
fn detector_ignores_a_marker_shaped_tail_whose_cap_is_not_digits() {
    // Arrange: three digitless caps, each ending the body exactly.
    for cap in ["", "some", "16k"] {
        let body = format!("{{\"model\":\"m\"}}... [truncated at {cap} bytes]");

        // Act
        let found = truncation_marker(body.as_bytes());

        // Assert
        assert!(
            found.is_none(),
            "cap `{cap}` is not decimal; expected no marker, got {found:?}",
        );
    }
}

/// Positive control for the test above: the same tail WITH a decimal
/// cap is the marker, so the digits rule cannot be tightened into
/// missing the real thing.
#[test]
fn detector_matches_a_marker_shaped_tail_whose_cap_is_digits() {
    for cap in ["0", "16384", "1048576"] {
        let body = format!("{{\"model\":\"m\"}}... [truncated at {cap} bytes]");

        let found = truncation_marker(body.as_bytes());

        assert_eq!(
            found.as_deref(),
            Some(&*format!("... [truncated at {cap} bytes]"))
        );
    }
}

/// A body that merely QUOTES a digitless marker-shaped tail inside a
/// string value still loads -- the loader-level counterpart of the
/// detector test above.
#[test]
fn loader_accepts_a_body_quoting_a_marker_shaped_tail_without_a_cap() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("scenario");
    fs::create_dir(&dir).unwrap();
    write_fixture(&dir, NEITHER, NEITHER);
    fs::write(
        dir.join(OUTGOING_BODY),
        serde_json::to_vec(&json!({
            "model": "m",
            "note": "... [truncated at some bytes]",
        }))
        .unwrap(),
    )
    .unwrap();

    let f = load_fixture(&dir).unwrap();

    assert_eq!(f.outgoing_request["model"], json!("m"));
}

// ---- the two roots' walk depths, asserted separately ----
//
// The driver corpus lands at `<root>/<lane>/<leaf>` and the
// live-box corpus is flat and request-id-keyed. The pairs below pin
// BOTH directions on BOTH walkers: a depth fix that "works" by
// walking everything everywhere would let a live-box fixture be
// found two deep, and a walker that silently skips every entry
// satisfies any load assertion that only counts what came back.

#[test]
fn the_driver_walk_loads_a_case_two_levels_deep_and_never_the_lane_directory() {
    // Arrange: two lanes, three cases.
    let tmp = tempdir().unwrap();
    plant_driver_case(tmp.path(), "anthropic-api", "plain-turn-01");
    plant_driver_case(tmp.path(), "anthropic-api", "thinking-01");
    plant_driver_case(tmp.path(), "openai-responses", "plain-turn-01");

    // Act
    let loaded = discover_driver_fixtures(tmp.path()).unwrap();

    // Assert: the three CASE directories loaded and neither lane
    // directory was offered to the loader as a fixture. `skipped`
    // is the load-bearing half -- before the two-level walk, the
    // lane directory itself was the entry and it counted here.
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["plain-turn-01", "thinking-01", "plain-turn-01"]);
    assert_eq!(
        loaded.skipped, 0,
        "a lane directory was walked as a fixture"
    );
    assert_eq!(loaded.entries_walked(), 3);
}

/// PAIRED CONTROL for the test above: a genuinely broken case two
/// levels deep must still be REACHED and counted. Without it, a
/// walker that skips every entry silently passes the clean-corpus
/// assertion, since a corpus of nothing has no unexpected skips.
#[test]
fn the_driver_walk_counts_a_broken_case_two_levels_deep_as_skipped() {
    // Arrange
    let tmp = tempdir().unwrap();
    plant_driver_case(tmp.path(), "anthropic-api", "good-01");
    let bad = plant_driver_case(tmp.path(), "anthropic-api", "broken-01");
    fs::remove_file(bad.join(META_JSON)).unwrap();

    // Act
    let loaded = discover_driver_fixtures(tmp.path()).unwrap();

    // Assert
    let names: Vec<_> = loaded.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["good-01"]);
    assert_eq!(loaded.skipped, 1);
    assert_eq!(loaded.entries_walked(), 2);
}

/// A lane directory holding nothing is corpus SHAPE, not corpus
/// content: it is neither a fixture nor a skipped fixture.
#[test]
fn an_empty_lane_directory_contributes_no_entry_to_the_driver_walk() {
    let tmp = tempdir().unwrap();
    fs::create_dir_all(tmp.path().join("anthropic-api")).unwrap();

    let loaded = discover_driver_fixtures(tmp.path()).unwrap();

    assert!(loaded.fixtures.is_empty());
    assert_eq!(loaded.skipped, 0);
    assert_eq!(loaded.entries_walked(), 0);
}

/// The live-box walk is unchanged and stays SINGLE-level: a fixture
/// one deep loads, and the same fixture planted two deep does not.
/// Its root is flat and request-id-keyed, and both replay drivers
/// walk it through `discover_fixtures`.
#[test]
fn the_live_box_walk_loads_one_level_deep_and_not_two() {
    // Arrange: the same fixture content at both depths, in
    // separate roots so neither can mask the other.
    let flat = tempdir().unwrap();
    plant_fixture(&flat.path().join("req-0001"));
    let nested = tempdir().unwrap();
    plant_fixture(&nested.path().join("anthropic-api").join("req-0001"));

    // Act
    let one_deep = discover_fixtures(flat.path()).unwrap();
    let two_deep = discover_fixtures(nested.path()).unwrap();

    // Assert
    let names: Vec<_> = one_deep.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["req-0001"]);
    assert_eq!(one_deep.skipped, 0);

    // The intermediate directory is what the flat walk reaches, and
    // it is not a fixture: nothing loads, and the entry is skipped
    // rather than invisible.
    assert!(
        two_deep.fixtures.is_empty(),
        "the live-box walk descended a level it must not",
    );
    assert_eq!(two_deep.skipped, 1);
}
