//! Wire conservation: a fixture's captured `ingress_request.json`
//! against its captured `outgoing_request.json`.
//!
//! Both files come from the SAME real request, so this harness re-runs no
//! routectl code, boots no daemon, and rebuilds no enrichment. It is a
//! pure data comparison, adjudicated by the lane class and the exception
//! table in [`super::lane`]: every divergence between the two bodies is
//! either an explained routectl transform or wire loss.
//!
//! # Orientation, and why it is load-bearing
//!
//! ```text
//! diff_all(actual = the OUTGOING body, expected = the NORMALIZED INGRESS body, ..)
//! ```
//!
//! That is the one orientation [`super::lane`]'s predicates are written
//! against. Swapping the two arguments inverts Added and Removed and
//! silently un-matches every matcher, which reads as "nothing is
//! explained" rather than as an error.
//!
//! # Normalize, THEN diff
//!
//! Array pairing in `diff_all` is positional. The dominant explained
//! transform on the anthropic lane removes `role:"system"` turns from the
//! MIDDLE of `messages[]`, so every later element shifts index: diffed
//! raw, that ONE transform reports a divergence at nearly every surviving
//! index, and the only exception broad enough to absorb it would cover
//! essentially the whole message array. So the lane's NORMALIZER entries
//! rewrite the ingress side first
//! ([`normalize_ingress_for_pair`]), and only the realigned pair is
//! diffed. Matcher entries stay post-hoc predicates over the returned
//! divergence set.
//!
//! The `_for_pair` form, not the lane-only one, is what this harness calls,
//! and the difference is load-bearing: the system-turn rewrite is applied
//! ONLY to a pair that evidences a lift (the wire lost exactly the ingress's
//! leading `role:"system"` turns). Applied unconditionally it would
//! manufacture the very misalignment it exists to remove on every capture
//! whose turns rode the wire in place, which is what a top-level `system`
//! from the client selects. Equal nonzero counts are diffed raw and
//! adjudicate clean; any other loss is diffed raw too and stays a finding,
//! because the production lift takes exactly the leading run.
//!
//! # Verdicts
//!
//! - FIDELITY lane: any divergence no exception explains is a FAILURE.
//! - TRANSLATION lane: report-only against a committed baseline of
//!   divergence PATHS. The signal is CHANGE, not emptiness -- a path
//!   ABSENT from the baseline fails, a path present in it is counted and
//!   reported. Writing a real translation whitelist here would be
//!   authoring the byte-fidelity milestone's spec as a table.
//! - An exception matching ZERO divergences on a POPULATED
//!   NON-GATEABLE lane is a FAILURE. An unexercised matcher is an
//!   untested claim, and a too-broad matcher is how a whitelist becomes
//!   a mute button. Scoped to the non-gateable (live-box) corpus because
//!   that is the corpus the exception table was measured against; see
//!   `unexercised_exception_failures` for why a gateable slice is no
//!   evidence about it.
//! - A gated lane with zero asserted fixtures, or ANY skip on a gated
//!   lane, is a FAILURE.
//! - DEGRADED (loud, but not a failure): nothing was asserted, or the
//!   corpus carried entries that would not load.
//!
//! # Reading the gated-lane list without weakening it
//!
//! [`resolve_gated_lanes_at`] maps exactly one error variant --
//! [`GatedLaneError::NoLanesListed`] -- onto [`GatedLanes::None`], and
//! propagates every other. That is NOT fail-open, because the two states
//! it distinguishes are different facts: `NoLanesListed` means the list
//! WAS read and parsed and deliberately names nothing yet, while an Io or
//! a malformed-line error means the list could not be read at all and its
//! contents are unknown. An empty gated set stays UNREPRESENTABLE from a
//! parse failure, which is what `unwrap_or_default` would have made it.
//!
//! # The translation baseline, and why an empty one is safe
//!
//! The baseline file is plain text, one `<ingress> <egress> <path>` triple
//! per line, `#` comments and blank lines ignored -- the same shape as the
//! gated-lane list, for the same reason (the whole content is a set of
//! tokens). It is keyed per LANE, not per path alone, so a path excused on
//! one translation lane is not excused on another.
//!
//! An EMPTY baseline is legal here, in deliberate contrast to the
//! gated-lane list's fail-closed emptiness, because the two files' empty
//! states point in opposite directions: an empty gated set would make
//! every gated comparison silently report-only, whereas an empty baseline
//! makes every translation divergence a failure. Emptiness is the strict
//! end of this file's range, so it needs no refusal. No translation-lane
//! fixture exists yet, so the committed file is comment-only.
//!
//! # Output is BOUNDED, deliberately
//!
//! Captured bodies are real prompt traffic. Failure text reports the
//! fixture name, the divergence count, KIND and PATH -- never a value,
//! never a subtree -- and the path names only keys the protocol vocabulary
//! recognizes at their position. A raw [`Divergence`] is never printed
//! through `render_verbose`, which renders both sides in full. Value
//! shape, where it helps, comes from [`bounded_body_diff`], which caps the
//! number of divergences shown and prints a value only when the vocabulary
//! lists it at that position.
//!
//! # Stated limit of what this harness proves
//!
//! `resign_cch_in_place`
//! (`crates/routectl-providers/src/claude_signing.rs`) rewrites five
//! lowercase hex characters of one `cch=` token inside the `system`
//! billing block AFTER the outgoing-body trace is emitted. It was present
//! in 133 of 250 outgoing bodies of a private corpus measured on
//! 2026-08-26 that no longer exists (no test asserts that count); it is
//! length-preserving, and is a silent no-op when the token is absent. So
//! the captured outgoing body differs from the true transmitted bytes by
//! exactly those five characters, and this harness -- which compares
//! captured ingress to captured outgoing -- cannot see them. Conservation
//! here therefore proves structural conservation up to that token; a
//! byte-identical deletion gate inherits the same limit.
//!
//! The transform gets NO exception entry: it produces no
//! ingress-vs-outgoing divergence at all, so an entry for it would match
//! zero divergences and the zero-match rule would correctly fail it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::gated_lanes::{GatedLaneError, read_gated_lanes_at};
use super::harness::{CorpusCounts, DiagnosticOutcome, bounded_body_diff, bounded_path};
use super::json_diff::{Divergence, DivergenceKind, diff_all};
use super::lane::{
    INGRESS_IDS, LaneClass, LaneKey, all_exceptions, class_for_dialects,
    egress_lane_from_fixture_kind, exceptions_for_lane, ingress_dialect, ingress_kind_label,
    mcp_tool_rename_explained, normalize_ingress_for_pair, provider_kind_label,
    tool_identity_preserved, unexplained_for_fixture,
};
use super::loader::{Fixture, fixture_label};

/// Paths excluded from the conservation comparison: NONE.
///
/// The replay drivers ignore `stream`, `anthropic_beta`, and
/// `stream_options` because they compare a bare `normalize_request` result
/// against a body the egress kept editing afterwards. Conservation compares
/// two CAPTURED bodies, so every such post-normalize edit is present on the
/// outgoing side exactly as it went out and is part of what conservation
/// adjudicates. Measured: the anthropic lane reduces to zero unexplained
/// divergences with no ignore list at all, so an entry here would only be
/// able to hide something.
const CONSERVATION_IGNORE_PATHS: &[&str] = &[];

/// Label used for a lane whose ingress dialect the capture did not record.
/// Not a dialect token: it can never collide with one from [`INGRESS_IDS`].
pub const UNPINNED_INGRESS_LABEL: &str = "<unpinned>";

/// Most divergence paths named in one fixture's failure text. The paths
/// identify the class; the tail repeats it.
const MAX_PATHS_REPORTED: usize = 5;

/// Serializes adjudication against every OTHER reader of the counters.
///
/// The per-exception match counters in [`super::lane`] are process-global
/// statics that only ever increase, so a zero-match gate has to read the
/// DELTA across its own walk. That delta is only attributable while no
/// other walk is running: two concurrent adjudications would each see the
/// other's hits and a genuinely unexercised entry could be credited with a
/// nonzero delta, passing a gate that should have failed.
///
/// This is deliberately the SAME lock the unit tests that touch
/// `Exception::matches` directly take. A private lock here would serialize
/// walks against walks while still racing those tests, which showed up as a
/// delta of 3 where 1 was asserted -- green alone, red in a full-suite run.
use super::lane::COUNTER_DELTA_LOCK as ADJUDICATION_LOCK;

// ---------------------------------------------------------------------
// Gated lanes
// ---------------------------------------------------------------------

/// The gated-lane set, resolved. Two states, and neither is "the list
/// could not be read" -- that stays an `Err`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatedLanes {
    /// The list was read and parsed and names no lane yet.
    None,
    /// The lane tokens the list names, in `kind_str()` vocabulary.
    Listed(Vec<String>),
}

impl GatedLanes {
    /// Whether `egress_token` is gated.
    pub fn is_gated(&self, egress_token: &str) -> bool {
        match self {
            Self::None => false,
            Self::Listed(lanes) => lanes.iter().any(|l| l == egress_token),
        }
    }

    /// The gated tokens, empty for [`GatedLanes::None`].
    pub fn tokens(&self) -> &[String] {
        match self {
            Self::None => &[],
            Self::Listed(lanes) => lanes,
        }
    }
}

/// Read the gated-lane list at `path`, mapping ONLY
/// [`GatedLaneError::NoLanesListed`] onto [`GatedLanes::None`].
///
/// See the module docs: the deliberately-empty list and an unreadable list
/// are different facts, and only the first one means "no lane is gated".
/// Every other variant propagates, so an empty gated set cannot be
/// manufactured out of a parse failure.
pub fn resolve_gated_lanes_at(path: &Path) -> Result<GatedLanes, GatedLaneError> {
    match read_gated_lanes_at(path) {
        Ok(lanes) => Ok(GatedLanes::Listed(lanes)),
        Err(GatedLaneError::NoLanesListed { .. }) => Ok(GatedLanes::None),
        Err(other) => Err(other),
    }
}

/// [`resolve_gated_lanes_at`] against the committed list.
pub fn resolve_gated_lanes() -> Result<GatedLanes, GatedLaneError> {
    resolve_gated_lanes_at(&super::gated_lanes::gated_lanes_path())
}

// ---------------------------------------------------------------------
// Translation baseline
// ---------------------------------------------------------------------

/// File name of the committed translation-lane divergence baseline, a
/// sibling of the two fixture roots and of the gated-lane list.
pub const TRANSLATION_BASELINE_FILE: &str = "translation_baseline.txt";

/// One baselined divergence path, keyed by the lane it was measured on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineEntry {
    /// `IngressAdapter::id()` spelling.
    pub ingress: String,
    /// [`super::lane::EgressLane::token`] spelling.
    pub egress: String,
    /// The divergence path, in `diff_all`'s syntax.
    pub path: String,
}

/// Why the translation baseline could not be read.
#[derive(Debug)]
pub enum BaselineError {
    /// The file is absent or unreadable. Distinct from an EMPTY baseline,
    /// which is legal: a missing file means the baseline is unknown, and
    /// an unknown baseline cannot adjudicate anything.
    Io {
        /// The file that could not be read.
        path: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// A line that is neither blank, a comment, nor an
    /// `<ingress> <egress> <path>` triple.
    Malformed {
        /// The file the line is in.
        path: String,
        /// 1-based line number.
        line_no: usize,
        /// The offending line, trimmed.
        line: String,
    },
}

impl std::fmt::Display for BaselineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "io error reading translation baseline {path}: {source}")
            }
            Self::Malformed {
                path,
                line_no,
                line,
            } => write!(
                f,
                "malformed baseline line {line_no} of {path}: `{line}`; \
                 expected `<ingress> <egress> <divergence-path>`"
            ),
        }
    }
}

impl std::error::Error for BaselineError {}

/// Path to the committed translation baseline.
pub fn translation_baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(TRANSLATION_BASELINE_FILE)
}

/// Read and parse the baseline at `path`. An empty result is legal -- see
/// the module docs for why this file's empty state is its STRICT end.
pub fn read_translation_baseline_at(path: &Path) -> Result<Vec<BaselineEntry>, BaselineError> {
    let text = std::fs::read_to_string(path).map_err(|source| BaselineError::Io {
        path: path.display().to_string(),
        source,
    })?;
    parse_translation_baseline(&text, &path.display().to_string())
}

/// [`read_translation_baseline_at`] against the committed file.
pub fn read_translation_baseline() -> Result<Vec<BaselineEntry>, BaselineError> {
    read_translation_baseline_at(&translation_baseline_path())
}

/// Parse the baseline body: one `<ingress> <egress> <path>` triple per
/// line, `#` comments and blank lines ignored.
pub fn parse_translation_baseline(
    text: &str,
    path: &str,
) -> Result<Vec<BaselineEntry>, BaselineError> {
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [ingress, egress, divergence_path] = fields[..] else {
            return Err(BaselineError::Malformed {
                path: path.to_string(),
                line_no: idx + 1,
                line: line.to_string(),
            });
        };
        out.push(BaselineEntry {
            ingress: ingress.to_string(),
            egress: egress.to_string(),
            path: divergence_path.to_string(),
        });
    }
    Ok(out)
}

/// Whether the baseline excuses `path` on this lane.
fn baseline_covers(baseline: &[BaselineEntry], ingress: &str, egress: &str, path: &str) -> bool {
    baseline
        .iter()
        .any(|e| e.ingress == ingress && e.egress == egress && e.path == path)
}

// ---------------------------------------------------------------------
// Run inputs and outputs
// ---------------------------------------------------------------------

/// One corpus root's contribution to a run.
pub struct CorpusSlice<'a> {
    /// Short label for failure text (the root's role, not its path).
    pub label: &'a str,
    /// Fixtures that loaded.
    pub fixtures: &'a [Fixture],
    /// Entries under this root that would not load.
    pub unloadable: usize,
    /// Whether a lane named in the gated list may be GATED on these
    /// fixtures. False for the live-box root, whose bodies are real
    /// prompts and are report-only whatever the list says.
    pub gateable: bool,
}

/// Three-valued run verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every asserted fixture conserved, every exception exercised.
    Pass,
    /// At least one unexplained divergence, unexercised exception,
    /// unresolvable lane, or gated-lane coverage hole.
    Fail,
    /// Nothing failed, but the run proved less than it should have.
    Degraded,
}

impl std::fmt::Display for Verdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Pass => "PASS",
            Self::Fail => "FAIL",
            Self::Degraded => "DEGRADED",
        })
    }
}

/// Per-lane counts. One of these renders one terminal line.
#[derive(Debug, Clone, Default)]
pub struct LaneSummary {
    /// Raw `meta.ingress_kind`, or [`UNPINNED_INGRESS_LABEL`]. It keys
    /// the lane and is printed through [`ingress_kind_label`], so two
    /// unrecognized values stay two lanes while neither is echoed.
    pub ingress: String,
    /// The egress lane token.
    pub egress: String,
    /// `None` when the ingress dialect is unpinned, so no class exists.
    pub class: Option<LaneClass>,
    /// Whether this lane is gated for the fixtures counted here.
    pub gated: bool,
    /// Whether the fixtures counted here came from a GATEABLE root, i.e.
    /// the synthetic driver corpus rather than the live-box captures.
    /// Distinct from `gated`, which additionally requires the lane to be
    /// named in the gated list: a driver-corpus lane nobody gates yet is
    /// still gateable, and it is gateability -- not gating -- that says
    /// whether these fixtures are evidence about the exception table.
    pub gateable: bool,
    /// Fixtures attributed to this lane, asserted or not.
    pub fixtures: usize,
    /// Fixtures actually compared.
    pub asserted: usize,
    /// Fixtures skipped without a comparison.
    pub skipped: usize,
    /// Fixtures whose ingress body a normalizer rewrote.
    pub normalized: usize,
    /// Divergences an exception explained.
    pub explained: usize,
    /// Divergences no exception explained.
    pub unexplained: usize,
    /// Unexplained divergences the translation baseline excused.
    pub report_only: usize,
    /// Fixtures that failed.
    pub failed: usize,
}

impl LaneSummary {
    const fn class_label(&self) -> &'static str {
        match self.class {
            Some(LaneClass::Fidelity) => "FIDELITY",
            Some(LaneClass::Translation) => "TRANSLATION",
            None => "UNKNOWN",
        }
    }
}

/// One exception's hits during a single run, measured as a DELTA around
/// the walk rather than read off the global counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionHits {
    /// The entry's stable id.
    pub id: &'static str,
    /// The lane it is claimed for.
    pub egress: &'static str,
    /// Hits contributed by THIS run.
    pub hits: usize,
}

/// Everything one run produced.
#[derive(Debug, Clone, Default)]
pub struct ConservationRun {
    /// Per-lane counts, ordered by `(ingress, egress)`.
    pub lanes: Vec<LaneSummary>,
    /// Per-exception hits contributed by this run.
    pub exception_hits: Vec<ExceptionHits>,
    /// Bounded failure messages. Non-empty means [`Verdict::Fail`].
    pub failures: Vec<String>,
    /// Loud-but-passing notes. Non-empty with no failures means
    /// [`Verdict::Degraded`].
    pub degradations: Vec<String>,
    /// Corpus entries that would not load, across all slices.
    pub unloadable: usize,
}

impl ConservationRun {
    /// The run's verdict.
    pub const fn verdict(&self) -> Verdict {
        if !self.failures.is_empty() {
            Verdict::Fail
        } else if !self.degradations.is_empty() {
            Verdict::Degraded
        } else {
            Verdict::Pass
        }
    }

    /// Fixtures compared, across every lane.
    pub fn asserted(&self) -> usize {
        self.lanes.iter().map(|l| l.asserted).sum()
    }

    /// The private-corpus diagnostic outcome of this run over a corpus
    /// that loaded `loaded` fixtures. Every failure line, fixture-level or
    /// table-level, is a DIFFERENCE and is counted in `failed`; a run that
    /// asserted nothing is UNUSABLE.
    pub fn into_outcome(self, loaded: usize) -> DiagnosticOutcome {
        let counts = CorpusCounts {
            loaded,
            unloadable: self.unloadable,
            asserted: self.asserted(),
            skipped: self.lanes.iter().map(|l| l.skipped).sum(),
            failed: self.failures.len(),
        };
        DiagnosticOutcome::classify(counts, self.failures)
    }

    /// Terminal output: [`Self::summary_lines`], then the verdict line.
    pub fn report_lines(&self) -> Vec<String> {
        let mut out = self.summary_lines();
        out.push(format!("conservation: {}", self.verdict()));
        out
    }

    /// One line per lane, one per exception, the unloadable count, then
    /// every degradation and failure; no verdict. Every line is bounded --
    /// no body value appears here.
    pub fn summary_lines(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .lanes
            .iter()
            .map(|lane| {
                format!(
                    "conservation: lane {}->{} class={} gated={} fixtures={} asserted={} \
                     explained={} unexplained={} report_only={} normalized={} skipped={} failed={}",
                    lane_ingress_label(&lane.ingress),
                    lane.egress,
                    lane.class_label(),
                    if lane.gated { "yes" } else { "no" },
                    lane.fixtures,
                    lane.asserted,
                    lane.explained,
                    lane.unexplained,
                    lane.report_only,
                    lane.normalized,
                    lane.skipped,
                    lane.failed,
                )
            })
            .collect();
        for hit in &self.exception_hits {
            out.push(format!(
                "conservation: exception {} (lane {}) matched {}",
                hit.id, hit.egress, hit.hits,
            ));
        }
        out.push(format!(
            "conservation: unloadable entries {}",
            self.unloadable
        ));
        for note in &self.degradations {
            out.push(format!("conservation: DEGRADED {note}"));
        }
        for failure in &self.failures {
            out.push(format!("conservation: FAILURE {failure}"));
        }
        out
    }
}

// ---------------------------------------------------------------------
// Adjudication
// ---------------------------------------------------------------------

/// What one fixture's comparison produced.
enum FixtureOutcome {
    /// Compared. Carries the divergence accounting.
    Compared {
        explained: usize,
        unexplained: usize,
        report_only: usize,
        normalized: bool,
        /// Every way this fixture failed. A list rather than one message
        /// because the divergence adjudication and the fixture-level
        /// tool-identity check are independent verdicts, and folding the
        /// second into the first would let a clean divergence set hide it.
        failures: Vec<String>,
    },
    /// Not compared, with a reason.
    Skipped(String),
}

/// A lane's ingress key as a summary line prints it: the unpinned label,
/// or the token through [`ingress_kind_label`].
fn lane_ingress_label(ingress: &str) -> String {
    if ingress == UNPINNED_INGRESS_LABEL {
        UNPINNED_INGRESS_LABEL.to_string()
    } else {
        ingress_kind_label(ingress)
    }
}

/// The `'static` spelling of an ingress token, so a resolved token can key
/// a [`LaneKey`]. Fails closed on anything outside [`INGRESS_IDS`].
fn static_ingress_token(token: &str) -> Option<&'static str> {
    INGRESS_IDS.iter().copied().find(|known| *known == token)
}

/// Render the unexplained subset as KIND + PATH only, capped.
///
/// Never a value and never a `Divergence`'s `render_verbose`. Each path goes
/// through the reporter's bounded path renderer, which names only keys the
/// protocol vocabulary recognizes at their position, so a captured custom
/// key never reaches the failure text.
fn bounded_paths(divergences: &[&Divergence]) -> String {
    let shown: Vec<String> = divergences
        .iter()
        .take(MAX_PATHS_REPORTED)
        .map(|d| {
            let kind = match d.kind {
                DivergenceKind::Added => "Added",
                DivergenceKind::Removed => "Removed",
                DivergenceKind::Changed => "Changed",
            };
            format!("{kind} at {}", bounded_path(d))
        })
        .collect();
    let mut out = format!("{} unexplained", divergences.len());
    if divergences.len() > shown.len() {
        out.push_str(&format!(" (first {} shown)", shown.len()));
    }
    out.push_str(": ");
    out.push_str(&shown.join("; "));
    out
}

/// Compare one fixture's two captured bodies.
fn compare_fixture(
    fixture: &Fixture,
    lane_key: &LaneKey,
    class: LaneClass,
    baseline: &[BaselineEntry],
) -> FixtureOutcome {
    let normalized_ingress = normalize_ingress_for_pair(
        lane_key,
        &fixture.ingress_request,
        &fixture.outgoing_request,
    );
    let normalized = normalized_ingress != fixture.ingress_request;
    let divergences = diff_all(
        &fixture.outgoing_request,
        &normalized_ingress,
        CONSERVATION_IGNORE_PATHS,
    );
    let residual = unexplained_for_fixture(lane_key, fixture, &divergences);
    let explained = divergences.len() - residual.len();
    let explained_divergences: Vec<&Divergence> = divergences
        .iter()
        .filter(|d| !residual.iter().any(|r| std::ptr::eq(*r, *d)))
        .collect();

    let (report_only, failing): (Vec<&Divergence>, Vec<&Divergence>) = match class {
        // A fidelity lane has no baseline: every residual divergence is
        // wire loss until an exception explains it.
        LaneClass::Fidelity => (Vec::new(), residual.clone()),
        LaneClass::Translation => residual
            .iter()
            .partition(|d| baseline_covers(baseline, lane_key.ingress, lane_key.egress, &d.path)),
    };

    let mut failures: Vec<String> = Vec::new();
    if !failing.is_empty() {
        let mut msg = format!(
            "fixture `{}` on lane {}->{} ({}): {}",
            fixture_label(&fixture.name),
            lane_key.ingress,
            lane_key.egress,
            match class {
                LaneClass::Fidelity => "no exception explains these",
                LaneClass::Translation => "these paths are absent from the translation baseline",
            },
            bounded_paths(&failing),
        );
        // Value SHAPE, through the bounded reporter: it caps how many
        // divergences print and what each may echo.
        if let Some(summary) = bounded_body_diff(
            &fixture.outgoing_request,
            &normalized_ingress,
            CONSERVATION_IGNORE_PATHS,
        ) {
            msg.push_str(&format!(" | bounded shape: {summary}"));
        }
        failures.push(msg);
    }
    // The companion check the mcp tool-rename entry owes at FIXTURE level:
    // a matcher sees one divergence at a time, so a rename this entry
    // explained per-name can still have collapsed two tool identities onto
    // one wire name. Owed only where the entry actually explained something
    // -- on any other fixture the arrays it reads carry no claim.
    if mcp_tool_rename_explained(fixture, &explained_divergences)
        && let Err(e) = tool_identity_preserved(&normalized_ingress, &fixture.outgoing_request)
    {
        failures.push(format!(
            "fixture `{}` on lane {}->{}: the tool-name rename was explained per name but \
             tool identity did not survive it: {e}",
            fixture_label(&fixture.name),
            lane_key.ingress,
            lane_key.egress,
        ));
    }

    FixtureOutcome::Compared {
        explained,
        unexplained: residual.len(),
        report_only: report_only.len(),
        normalized,
        failures,
    }
}

/// Adjudicate every fixture in `slices`.
///
/// Holds [`ADJUDICATION_LOCK`] for the whole walk so the per-exception
/// counter deltas it reports are attributable to this run.
pub fn adjudicate(
    slices: &[CorpusSlice<'_>],
    gated: &GatedLanes,
    baseline: &[BaselineEntry],
) -> ConservationRun {
    let _guard = ADJUDICATION_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let before: Vec<usize> = all_exceptions().iter().map(|e| e.matched_count()).collect();

    let mut run = ConservationRun::default();
    // (ingress label, egress token, gateable) -> summary. `gateable` is
    // part of the key so a lane present under both roots does not report
    // the live-box fixtures as gated.
    let mut lanes: BTreeMap<(String, String, bool), LaneSummary> = BTreeMap::new();

    for slice in slices {
        run.unloadable += slice.unloadable;
        for fixture in slice.fixtures {
            let Ok(egress) = egress_lane_from_fixture_kind(&fixture.meta.provider_kind) else {
                run.failures.push(format!(
                    "fixture `{}` ({}): meta.provider_kind {} resolves to no egress lane",
                    fixture_label(&fixture.name),
                    slice.label,
                    provider_kind_label(&fixture.meta.provider_kind),
                ));
                continue;
            };
            let egress_token = egress.token();
            let gated_here = slice.gateable && gated.is_gated(egress_token);

            let ingress_raw = fixture.meta.ingress_kind.as_str();
            let ingress_label = if ingress_raw.is_empty() {
                UNPINNED_INGRESS_LABEL.to_string()
            } else {
                ingress_raw.to_string()
            };
            let entry = lanes
                .entry((
                    ingress_label.clone(),
                    egress_token.to_string(),
                    slice.gateable,
                ))
                .or_insert_with(|| LaneSummary {
                    ingress: ingress_label,
                    egress: egress_token.to_string(),
                    gated: gated_here,
                    gateable: slice.gateable,
                    ..LaneSummary::default()
                });
            entry.fixtures += 1;

            // The meta contract's EMPTY ingress_kind means the capture
            // could not observe the dialect. The loader's stance on an
            // unpinned field is to refuse the individual fixture, so this
            // is a skip; a NON-empty value outside the vocabulary is a
            // fixture-authoring bug or vocabulary drift and fails closed.
            if ingress_raw.is_empty() {
                entry.skipped += 1;
                continue;
            }
            let (Some(ingress_static), Ok(ingress_dialect_resolved)) = (
                static_ingress_token(ingress_raw),
                ingress_dialect(ingress_raw),
            ) else {
                run.failures.push(format!(
                    "fixture `{}` ({}): meta.ingress_kind {} resolves to no ingress dialect",
                    fixture_label(&fixture.name),
                    slice.label,
                    ingress_kind_label(ingress_raw),
                ));
                continue;
            };
            let class = class_for_dialects(ingress_dialect_resolved, egress.dialect());
            entry.class = Some(class);
            let lane_key = LaneKey {
                ingress: ingress_static,
                egress: egress_token,
            };

            match compare_fixture(fixture, &lane_key, class, baseline) {
                FixtureOutcome::Skipped(reason) => {
                    entry.skipped += 1;
                    eprintln!(
                        "conservation: skipping fixture `{}`: {reason}",
                        fixture_label(&fixture.name),
                    );
                }
                FixtureOutcome::Compared {
                    explained,
                    unexplained: residual,
                    report_only,
                    normalized,
                    failures,
                } => {
                    entry.asserted += 1;
                    entry.explained += explained;
                    entry.unexplained += residual;
                    entry.report_only += report_only;
                    entry.normalized += usize::from(normalized);
                    if !failures.is_empty() {
                        entry.failed += 1;
                        run.failures.extend(failures);
                    }
                }
            }
        }
    }

    run.exception_hits = all_exceptions()
        .iter()
        .zip(before)
        .map(|(entry, was)| ExceptionHits {
            id: entry.id,
            egress: entry.lane.egress,
            hits: entry.matched_count().saturating_sub(was),
        })
        .collect();
    run.lanes = lanes.into_values().collect();

    run.failures.extend(unexercised_exception_failures(
        &run.lanes,
        &run.exception_hits,
    ));
    run.failures
        .extend(gated_lane_failures(&run.lanes, gated, slices));
    run.degradations.extend(degradations(&run));
    run
}

/// Exceptions that matched nothing on a NON-GATEABLE lane that HAS
/// asserted fixtures.
///
/// Reads the per-run DELTAS, never the global counters: those are
/// process-global statics shared by every walk in the binary, so a global
/// read credits an entry with hits some other walk contributed and passes
/// a gate that should have failed.
///
/// GATEABLE lanes are excluded, and the exclusion is the rule's scope
/// rather than a softening of it. The exception table's hit counts were
/// measured across the live-box corpus -- hundreds of real requests, in
/// which every entry fires. The gateable (driver) corpus is synthetic and
/// grows one deliberately-chosen case at a time, and a case cannot
/// exercise every entry by construction: a plain base-url turn sends zero
/// system turns, leaves thinking off, and names a model whose alias
/// resolves without a suffix, so three of the four anthropic entries are
/// unreachable from it. Counting that as an untested claim would indict
/// the table over a slice that is no evidence about it, and the only way
/// to satisfy such a rule is to force the first driver case to trip all
/// four -- which makes the case a special-case of the transform list and
/// still breaks on the second case. The driver corpus's own coverage
/// question is a different question, and `gated_lane_failures` answers it.
pub fn unexercised_exception_failures(
    lanes: &[LaneSummary],
    hits: &[ExceptionHits],
) -> Vec<String> {
    let mut out = Vec::new();
    for lane in lanes.iter().filter(|l| l.asserted > 0 && !l.gateable) {
        for hit in hits.iter().filter(|h| h.egress == lane.egress) {
            if hit.hits == 0 {
                out.push(format!(
                    "exception `{}` matched zero divergences on populated lane {}->{} \
                     ({} fixture(s) asserted); an unexercised entry is an untested claim",
                    hit.id,
                    lane_ingress_label(&lane.ingress),
                    lane.egress,
                    lane.asserted,
                ));
            }
        }
    }
    out
}

/// A gated lane with no asserted fixture, or with any skip, is a failure.
fn gated_lane_failures(
    lanes: &[LaneSummary],
    gated: &GatedLanes,
    slices: &[CorpusSlice<'_>],
) -> Vec<String> {
    if !slices.iter().any(|s| s.gateable) {
        // Nothing gateable was walked at all, so the gated list says
        // nothing about this run. The zero-coverage question belongs to
        // the run that DOES walk the driver root.
        return Vec::new();
    }
    let mut out = Vec::new();
    for token in gated.tokens() {
        let gated_lanes: Vec<&LaneSummary> = lanes
            .iter()
            .filter(|l| l.gated && &l.egress == token)
            .collect();
        let asserted: usize = gated_lanes.iter().map(|l| l.asserted).sum();
        let skipped: usize = gated_lanes.iter().map(|l| l.skipped).sum();
        if asserted == 0 {
            out.push(format!(
                "gated lane `{token}` has zero asserted fixtures; a gate at zero coverage \
                 is decorative green",
            ));
        }
        if skipped > 0 {
            out.push(format!(
                "gated lane `{token}` skipped {skipped} fixture(s); a gated lane admits no skip",
            ));
        }
    }
    out
}

/// Loud-but-passing notes: the run proved less than it should have.
fn degradations(run: &ConservationRun) -> Vec<String> {
    let mut out = Vec::new();
    if run.unloadable > 0 {
        out.push(format!(
            "{} corpus entry/entries would not load, so they were never compared",
            run.unloadable,
        ));
    }
    if run.asserted() == 0 {
        out.push("no fixture was asserted; the run proves nothing".to_string());
    }
    for lane in run.lanes.iter().filter(|l| l.asserted == 0 && !l.gated) {
        out.push(format!(
            "non-gated lane {}->{} has {} fixture(s) and none asserted",
            lane_ingress_label(&lane.ingress),
            lane.egress,
            lane.fixtures,
        ));
    }
    out
}
