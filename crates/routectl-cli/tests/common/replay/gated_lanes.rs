//! The gated-lane list: which egress lanes of the DRIVER corpus a
//! consumer is allowed to gate on.
//!
//! Deliberately a plain text file of lane ids, one per line, with `#`
//! comments and blank lines tolerated -- not TOML, not JSON, no schema.
//! The list is a set of tokens in the `kind_str()` vocabulary of
//! `ProviderEntry`; a structured format would only add a parse surface
//! and a version field to a file whose entire content is that set.
//!
//! Reading is FAIL-CLOSED in both directions. A list that cannot be
//! read, cannot be parsed, or names no lane at all is an error rather
//! than an empty gated set: an empty set would silently downgrade every
//! gated comparison to report-only, which looks identical to a passing
//! gate. The reciprocal check -- a lane named here with zero fixtures
//! behind it -- belongs to the consumer that walks the corpus.

use std::fs;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Error returned while resolving the gated-lane list. Every variant
/// carries the file path so a test can name it.
#[derive(Debug, Error)]
pub enum GatedLaneError {
    #[error("io error reading gated-lane list {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error(
        "malformed lane id `{line}` on line {line_no} of {path}: \
         expected a lowercase `kind_str()` token ([a-z0-9-])"
    )]
    MalformedLaneId {
        path: String,
        line_no: usize,
        line: String,
    },
    #[error("duplicate lane id `{lane}` on line {line_no} of {path}")]
    DuplicateLaneId {
        path: String,
        line_no: usize,
        lane: String,
    },
    #[error(
        "gated-lane list {path} names no lane; refusing to report an empty gated set \
         (an empty set makes every gated comparison silently report-only)"
    )]
    NoLanesListed { path: String },
}

/// File name of the gated-lane list, a sibling of the two fixture roots.
pub const GATED_LANES_FILE: &str = "gated_lanes.txt";

/// Path to the committed gated-lane list.
pub fn gated_lanes_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(GATED_LANES_FILE)
}

/// Read and parse the committed gated-lane list.
pub fn read_gated_lanes() -> Result<Vec<String>, GatedLaneError> {
    read_gated_lanes_at(&gated_lanes_path())
}

/// Read and parse a gated-lane list at an explicit path.
pub fn read_gated_lanes_at(path: &Path) -> Result<Vec<String>, GatedLaneError> {
    let text = fs::read_to_string(path).map_err(|e| GatedLaneError::Io {
        path: path.display().to_string(),
        source: e,
    })?;
    parse_gated_lanes(&text, &path.display().to_string())
}

/// Parse the list body: one lane id per line, `#` comments and blank
/// lines ignored, surrounding whitespace trimmed.
pub fn parse_gated_lanes(text: &str, path: &str) -> Result<Vec<String>, GatedLaneError> {
    let mut lanes: Vec<String> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !is_lane_id(line) {
            return Err(GatedLaneError::MalformedLaneId {
                path: path.to_string(),
                line_no,
                line: line.to_string(),
            });
        }
        if lanes.iter().any(|l| l == line) {
            return Err(GatedLaneError::DuplicateLaneId {
                path: path.to_string(),
                line_no,
                lane: line.to_string(),
            });
        }
        lanes.push(line.to_string());
    }
    if lanes.is_empty() {
        return Err(GatedLaneError::NoLanesListed {
            path: path.to_string(),
        });
    }
    Ok(lanes)
}

/// Whether `lane` (a fixture's `meta.lane`) is in the gated set.
pub fn is_lane_gated(gated: &[String], lane: &str) -> bool {
    gated.iter().any(|l| l == lane)
}

/// A lane id is a `kind_str()` token: lowercase ASCII alphanumerics and
/// `-`, nothing else. Rejecting anything wider is what makes a stray
/// heading, a TOML table header, or a commented-out entry missing its
/// `#` an error instead of a phantom lane no fixture can ever match.
fn is_lane_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
