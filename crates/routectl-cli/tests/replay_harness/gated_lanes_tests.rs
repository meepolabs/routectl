use std::{fs, path::PathBuf};

use tempfile::tempdir;

use crate::common::replay::gated_lanes::{
    GATED_LANES_FILE, GatedLaneError, gated_lanes_path, is_lane_gated, parse_gated_lanes,
    read_gated_lanes, read_gated_lanes_at,
};

/// The real `kind_str()` tokens -- the only values that ever appear
/// in this file, so the accept case is drawn from them rather than
/// from a toy string.
const REAL_LANES: &[&str] = &[
    "anthropic-api",
    "openai-compat",
    "openai-responses",
    "bedrock",
    "gemini",
];

#[test]
fn parses_one_lane_id_per_line_ignoring_blanks_and_comments() {
    let text = "# gated lanes\n\nanthropic-api\n\n  openai-compat  \n# trailing note\n";

    let lanes = parse_gated_lanes(text, "gated_lanes.txt").unwrap();

    assert_eq!(lanes, vec!["anthropic-api", "openai-compat"]);
}

#[test]
fn reports_a_listed_lane_as_gated_and_an_unlisted_lane_as_not_gated() {
    let text = "anthropic-api\nopenai-compat\n";
    let lanes = parse_gated_lanes(text, "gated_lanes.txt").unwrap();

    assert!(is_lane_gated(&lanes, "anthropic-api"));
    assert!(is_lane_gated(&lanes, "openai-compat"));
    assert!(!is_lane_gated(&lanes, "bedrock"));
    assert!(!is_lane_gated(&lanes, ""));
}

/// Positive control for the charset rule below: every real lane
/// token must parse, so the rule cannot be tightened into rejecting
/// the values the file exists to hold.
#[test]
fn accepts_every_real_lane_token() {
    let text = REAL_LANES.join("\n");

    let lanes = parse_gated_lanes(&text, "gated_lanes.txt").unwrap();

    assert_eq!(lanes, REAL_LANES);
}

#[test]
fn rejects_a_malformed_lane_id_naming_the_line() {
    let text = "anthropic-api\n[lanes]\n";

    let err = parse_gated_lanes(text, "gated_lanes.txt").unwrap_err();

    match &err {
        GatedLaneError::MalformedLaneId { line_no, line, .. } => {
            assert_eq!(*line_no, 2);
            assert_eq!(line, "[lanes]");
        }
        other => panic!("expected MalformedLaneId, got {other:?}"),
    }
}

#[test]
fn rejects_a_duplicate_lane_id() {
    let text = "anthropic-api\nanthropic-api\n";

    let err = parse_gated_lanes(text, "gated_lanes.txt").unwrap_err();

    assert!(
        matches!(err, GatedLaneError::DuplicateLaneId { line_no: 2, .. }),
        "expected DuplicateLaneId on line 2, got {err:?}",
    );
}

/// Fail-closed: a file whose lane set is empty must NOT read as
/// "nothing is gated" -- that is indistinguishable from a green gate.
#[test]
fn fails_closed_when_the_list_names_no_lane() {
    for text in ["", "\n\n", "# populated by the driver task\n"] {
        let err = parse_gated_lanes(text, "gated_lanes.txt").unwrap_err();
        assert!(
            matches!(err, GatedLaneError::NoLanesListed { .. }),
            "expected NoLanesListed for {text:?}, got {err:?}",
        );
    }
}

#[test]
fn fails_closed_when_the_list_file_is_absent() {
    let tmp = tempdir().unwrap();
    let missing = tmp.path().join(GATED_LANES_FILE);

    let err = read_gated_lanes_at(&missing).unwrap_err();

    match &err {
        GatedLaneError::Io { path, .. } => assert!(
            path.contains(GATED_LANES_FILE),
            "error did not name the list file: {path}",
        ),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn reads_a_lane_list_from_disk() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join(GATED_LANES_FILE);
    fs::write(&path, "# header\nbedrock\n").unwrap();

    let lanes = read_gated_lanes_at(&path).unwrap();

    assert_eq!(lanes, vec!["bedrock"]);
}

/// The committed list lives where the reader looks for it.
#[test]
fn committed_lane_list_path_is_a_sibling_of_the_fixture_roots() {
    let path = gated_lanes_path();

    assert!(path.exists(), "{} not present", path.display());
    assert_eq!(
        path.parent().unwrap(),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
    );
}

/// Pins the COMMITTED file's parse outcome as an EXACT set, not a
/// membership check: a `contains` assertion would let a lane be added
/// to the list silently, and the whole risk of this file is an entry
/// no committed fixture backs. Asserting the full vector makes every
/// future lane addition turn this test red, which is the review
/// moment each entry deserves.
#[test]
fn the_committed_lane_list_names_exactly_the_lanes_committed_fixtures_back() {
    let lanes = read_gated_lanes().expect("the committed lane list must parse");

    assert_eq!(lanes, vec!["anthropic-api".to_string()]);
}
