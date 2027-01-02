//! The undeclared differences of one compared body, kept for a report: where
//! they were found and what they are, without any content.

use super::diff::Finding;
use super::edits::PathClass;
use super::lane::{Lane, Leg};
use super::path::WirePath;

/// Most patterns one [`WireChange`] names.
pub const MAX_CHANGE_PATTERNS: usize = 8;

/// Most findings of one comparison read for their patterns. A lost list
/// repeats one pattern per element, and rendering it costs an allocation.
const MAX_FINDINGS_READ: usize = 4096;

/// A place in a wire body as [`WirePath::pattern`] renders it: indices and
/// masked keys as wildcards. Made from a [`WirePath`] only, so it holds no
/// key the path rule masks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirePattern(Box<str>);

impl WirePattern {
    /// The rendered pattern.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&WirePath> for WirePattern {
    fn from(path: &WirePath) -> Self {
        Self(path.pattern().into_boxed_str())
    }
}

/// Differences of one class found on one leg of one lane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireChange {
    lane: Lane,
    leg: Leg,
    class: PathClass,
    patterns: Vec<WirePattern>,
}

impl WireChange {
    /// The lane that was compared.
    pub const fn lane(&self) -> Lane {
        self.lane
    }

    /// The direction of the compared body.
    pub const fn leg(&self) -> Leg {
        self.leg
    }

    /// How the places differ.
    pub const fn class(&self) -> PathClass {
        self.class
    }

    /// The first [`MAX_CHANGE_PATTERNS`] distinct places, in the order they
    /// were found.
    pub fn patterns(&self) -> &[WirePattern] {
        &self.patterns
    }

    fn add(&mut self, path: &WirePath) {
        if self.patterns.len() >= MAX_CHANGE_PATTERNS {
            return;
        }
        let pattern = WirePattern::from(path);
        if !self.patterns.contains(&pattern) {
            self.patterns.push(pattern);
        }
    }
}

/// Add `findings`, made on `leg` of `lane`, to `changes`: one entry per lane,
/// leg and class.
pub fn merge_findings(changes: &mut Vec<WireChange>, lane: Lane, leg: Leg, findings: &[Finding]) {
    for finding in findings.iter().take(MAX_FINDINGS_READ) {
        let class = finding.class;
        let known = changes
            .iter()
            .position(|c| c.lane == lane && c.leg == leg && c.class == class);
        if let Some(change) = known.and_then(|at| changes.get_mut(at)) {
            change.add(&finding.path);
        } else {
            changes.push(WireChange {
                lane,
                leg,
                class,
                patterns: vec![WirePattern::from(&finding.path)],
            });
        }
    }
}
