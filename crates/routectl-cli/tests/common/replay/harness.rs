//! Shared bits across the replay test drivers (`replay_egress.rs`,
//! `replay_ingress.rs`) and the other private-corpus diagnostics: the
//! two fixture-root locators, the private-corpus loader and the
//! four-way [`DiagnosticOutcome`] an explicitly run diagnostic ends in,
//! the loader-vector to `HeaderMap` bridge, the per-fixture outcome
//! enum, the ingress-adapter lookup keyed on `meta.ingress_kind`, the
//! residual enrichment skip-reason helper, and the value-bounded
//! divergence summary the drivers report failures through.
//!
//! A private-corpus diagnostic is an ignored test run by exact name. It
//! never reads `ok` when it compared nothing: an absent or unreadable
//! root ends in `UNAVAILABLE:`, a corpus with nothing loaded or nothing
//! asserted in `UNUSABLE:`, any per-fixture failure in `DIFFERENCE:`,
//! and only a run with at least one asserted fixture passes, printing
//! one count line.
//!
//! These were duplicated verbatim across both test files until they
//! grew in lockstep one too many times. Hoisting them removes the
//! "edit one, forget the other" failure mode without introducing a
//! provider-registry abstraction (over-engineering for three
//! providers; see the cross-reference comments in the egress / ingress
//! match arms).

use std::path::{Path, PathBuf};

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use routectl_cli::ingress::IngressAdapter;
use routectl_cli::ingress::anthropic::AnthropicIngress;
use routectl_cli::ingress::openai::OpenAiIngress;
use routectl_cli::ingress::openai_responses::ResponsesIngress;
use routectl_core::ChatRequest;
use serde_json::Value;

use super::json_diff::{Divergence, DivergenceKind, diff_all};
pub use super::loader::json_error_class;
use super::loader::{Fixture, LoadedCorpus, ReplayError, discover_fixtures};

/// LIVE-BOX fixture root: bodies captured from a real routectl session
/// by `scripts/capture_fixtures.sh`. Per-contributor, gitignored, and
/// REPORT-ONLY -- these bodies carry the operator's real prompts and
/// model outputs, so a comparison over this root may never become a
/// commit gate, and the corpus may never be committed.
///
/// Only explicitly run, ignored diagnostics read it, through
/// [`load_private_corpus`]; an absent root ends such a run as
/// UNAVAILABLE, never as a pass (see [`DiagnosticOutcome`]).
pub fn local_root() -> PathBuf {
    fixtures_dir().join("captured")
}

/// DRIVER fixture root: bodies produced by the hermetic fixture
/// drivers. Canonical, and the ONLY root eligible for gating -- a
/// driver-generated body contains nothing personal by construction.
///
/// The corpus under this root is COMMITTED. Which of its lanes a
/// consumer may gate on still comes from
/// [`super::gated_lanes`], not from mere presence under this root.
pub fn driver_root() -> PathBuf {
    fixtures_dir().join("driver")
}

/// Parent of both fixture roots. The SEPARATION IS A DIRECTORY
/// BOUNDARY, not a naming convention: with one root, "never gate the
/// live-box corpus" is a discipline someone has to keep, and the first
/// lapse turns the operator's private traffic into a commit gate.
fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Build a `HeaderMap` from the `(name, value)` pairs persisted in a
/// fixture's `*.headers.json`. A pair the `http` crate refuses to
/// accept is logged to stderr (with the offending name) and skipped --
/// this is a fixture-authoring bug we want to surface, but failing the
/// whole test on it would mask the comparator output that pinpoints
/// the real wire-shape issue.
pub fn headers_from_pairs(pairs: &[(String, String)]) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in pairs {
        let parsed_name = if let Ok(n) = HeaderName::from_bytes(name.as_bytes()) {
            n
        } else {
            eprintln!(
                "[replay] dropping malformed header name `{name}` (header value not echoed; \
                 fix the fixture's *.headers.json)",
            );
            continue;
        };
        let parsed_value = if let Ok(v) = HeaderValue::from_str(value) {
            v
        } else {
            eprintln!(
                "[replay] dropping malformed header value on `{name}` \
                 (value not echoed; fix the fixture's *.headers.json)",
            );
            continue;
        };
        out.insert(parsed_name, parsed_value);
    }
    out
}

/// Outcome of one fixture's run. `Skipped` carries a human-readable
/// reason so the test driver can surface it as an info log rather than
/// a failure. `Asserted` means the fixture was exercised end-to-end.
pub enum FixtureOutcome {
    Asserted,
    Skipped(String),
}

/// Why a private corpus root could not be opened. `detail` names the
/// path and the failure class only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusUnavailable {
    pub detail: String,
}

/// Open the private corpus at `root`, one directory level deep.
///
/// `Err` when there is nothing to walk: the root is absent (the
/// fresh-checkout state), is not a directory, or cannot be read. A root
/// that opens yields `Ok` even when it loads nothing; an empty or
/// all-unloadable corpus is the classifier's UNUSABLE, not an error here.
pub fn load_private_corpus(root: &Path) -> Result<LoadedCorpus, CorpusUnavailable> {
    let unavailable = |why: String| CorpusUnavailable {
        detail: format!("private corpus root {} {why}", root.display()),
    };
    match std::fs::metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(unavailable("is not present".to_string()));
        }
        Err(e) => return Err(unavailable(format!("cannot be read ({:?})", e.kind()))),
        Ok(meta) if !meta.is_dir() => return Err(unavailable("is not a directory".to_string())),
        Ok(_) => {}
    }
    discover_fixtures(root).map_err(|e| match e {
        ReplayError::Io { source, .. } => {
            unavailable(format!("cannot be read ({:?})", source.kind()))
        }
        _ => unavailable("cannot be read".to_string()),
    })
}

/// Counts behind a diagnostic outcome. `loaded` and `unloadable` come
/// from the corpus walk; `asserted`, `skipped` and `failed` from the
/// per-fixture runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CorpusCounts {
    pub loaded: usize,
    pub unloadable: usize,
    pub asserted: usize,
    pub skipped: usize,
    pub failed: usize,
}

impl std::fmt::Display for CorpusCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "loaded={} unloadable={} asserted={} skipped={} failed={}",
            self.loaded, self.unloadable, self.asserted, self.skipped, self.failed,
        )
    }
}

/// How an explicitly run private-corpus diagnostic ended. A run that
/// compared nothing is never a pass: it is UNAVAILABLE when there was no
/// corpus to open and UNUSABLE when the corpus yielded no asserted
/// fixture.
///
/// Failure lines must stay bounded to fixture names, divergence paths and
/// kinds, error classes and counts: the corpus is real prompt traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticOutcome {
    Unavailable(CorpusUnavailable),
    Unusable(CorpusCounts),
    Difference {
        counts: CorpusCounts,
        failures: Vec<String>,
    },
    Pass(CorpusCounts),
}

impl From<CorpusUnavailable> for DiagnosticOutcome {
    fn from(unavailable: CorpusUnavailable) -> Self {
        Self::Unavailable(unavailable)
    }
}

impl DiagnosticOutcome {
    /// Classify a finished run. Any failure is a DIFFERENCE, whatever else
    /// happened; otherwise a run with nothing loaded or nothing asserted
    /// is UNUSABLE.
    pub fn classify(counts: CorpusCounts, failures: Vec<String>) -> Self {
        if !failures.is_empty() {
            Self::Difference { counts, failures }
        } else if counts.loaded == 0 || counts.asserted == 0 {
            Self::Unusable(counts)
        } else {
            Self::Pass(counts)
        }
    }

    /// The run's counts; `None` for UNAVAILABLE, which walked nothing.
    pub const fn counts(&self) -> Option<&CorpusCounts> {
        match self {
            Self::Unavailable(_) => None,
            Self::Unusable(counts) | Self::Pass(counts) | Self::Difference { counts, .. } => {
                Some(counts)
            }
        }
    }

    /// The outcome's message prefix; `PASS` for a pass.
    pub const fn prefix(&self) -> &'static str {
        match self {
            Self::Unavailable(_) => "UNAVAILABLE",
            Self::Unusable(_) => "UNUSABLE",
            Self::Difference { .. } => "DIFFERENCE",
            Self::Pass(_) => "PASS",
        }
    }

    /// The outcome rendered for the diagnostic `test_name`, starting with
    /// [`Self::prefix`] and a colon.
    pub fn report(&self, test_name: &str) -> String {
        let prefix = self.prefix();
        match self {
            Self::Unavailable(u) => format!("{prefix}: {test_name}: {}", u.detail),
            Self::Unusable(counts) => format!(
                "{prefix}: {test_name}: {counts}; a run that compares nothing is not a pass"
            ),
            Self::Difference { counts, failures } => format!(
                "{prefix}: {test_name}: {counts}\n  - {}",
                failures.join("\n  - ")
            ),
            Self::Pass(counts) => format!("{prefix}: {test_name}: {counts}"),
        }
    }

    /// End the diagnostic: print the one count line on a pass, panic with
    /// the report on every other outcome.
    pub fn conclude(&self, test_name: &str) {
        let report = self.report(test_name);
        if matches!(self, Self::Pass(_)) {
            eprintln!("{report}");
        } else {
            panic!("{report}");
        }
    }
}

/// Per-run tally of fixture outcomes over one loaded corpus, shared by
/// every private-corpus diagnostic so the verdict rules cannot drift
/// between them.
#[derive(Debug, Default)]
pub struct ReplayTally {
    pub loaded: usize,
    pub unloadable: usize,
    pub asserted: usize,
    pub skipped: usize,
    pub failures: Vec<String>,
}

impl ReplayTally {
    /// An empty tally for `corpus`, carrying its loaded and unloadable
    /// counts.
    pub const fn for_corpus(corpus: &LoadedCorpus) -> Self {
        Self {
            loaded: corpus.fixtures.len(),
            unloadable: corpus.skipped,
            asserted: 0,
            skipped: 0,
            failures: Vec::new(),
        }
    }

    /// Fold one fixture's outcome into the tally, logging a skip with its
    /// reason under the driver's `[log_tag]`.
    pub fn record(
        &mut self,
        log_tag: &str,
        fixture_name: &str,
        outcome: Result<FixtureOutcome, String>,
    ) {
        match outcome {
            Ok(FixtureOutcome::Asserted) => self.asserted += 1,
            Ok(FixtureOutcome::Skipped(reason)) => {
                eprintln!("[{log_tag}] skipping fixture `{fixture_name}`: {reason}");
                self.skipped += 1;
            }
            Err(msg) => self
                .failures
                .push(format!("fixture `{fixture_name}`: {msg}")),
        }
    }

    /// The run's counts so far.
    pub const fn counts(&self) -> CorpusCounts {
        CorpusCounts {
            loaded: self.loaded,
            unloadable: self.unloadable,
            asserted: self.asserted,
            skipped: self.skipped,
            failed: self.failures.len(),
        }
    }

    /// Classify the run; see [`DiagnosticOutcome::classify`].
    pub fn outcome(self) -> DiagnosticOutcome {
        let counts = self.counts();
        DiagnosticOutcome::classify(counts, self.failures)
    }
}

/// A bounded class for a routectl error: the variant, plus the refusal
/// reason when it carries one. Never the Display text, which can quote
/// the request values a parse or normalization step refused.
pub fn error_class(err: &routectl_core::Error) -> String {
    use routectl_core::Error;
    let variant = match err {
        Error::Upstream { status, .. } => return format!("upstream(status={status})"),
        Error::NormalizeRequest(..) => "normalize-request",
        Error::NormalizeResponse(..) => "normalize-response",
        Error::Validation(..) => "validation",
        Error::LocalRefusal { .. } => "local-refusal",
        Error::Streaming(_) => "streaming",
        Error::Json(_) => "json",
        Error::Io(_) => "io",
        _ => "other",
    };
    err.refusal_reason().map_or_else(
        || variant.to_string(),
        |reason| format!("{variant}({})", reason.as_str()),
    )
}

/// Model substrings whose replay needs an overlay value that NOTHING in
/// the fixture pins and the harness cannot derive -- the residual of the
/// former blanket enrichment filter.
///
/// The rule for membership: a knob stays here only when its value is a
/// free operator choice in `[models.X]` that `meta.json` does not record.
///
/// Today the sole member is the DeepSeek reasoning family, which depends
/// on `history_reasoning`: `Auto` strips outgoing reasoning history and
/// `Preserve` emits it, the captured body shows which one was in force,
/// and no fixture field says which the operator configured. Guessing
/// would turn a config difference into a wire-shape failure.
///
/// Matching is substring + case-insensitive so capture-rig variants
/// (`deepseek-v4`, `deepseek/deepseek-chat`, ...) all hit.
pub const ENRICHMENT_DEPENDENT_MODELS: &[&str] = &["deepseek"];

fn model_matches(model: &str, needles: &[&str]) -> bool {
    let lc = model.to_ascii_lowercase();
    needles.iter().any(|needle| lc.contains(needle))
}

/// Residual enrichment filter: skip a fixture whose model needs an
/// overlay value the replay can neither read off the fixture nor derive.
/// Returns `None` for every other fixture.
pub fn enrichment_skip_reason(fixture: &Fixture) -> Option<String> {
    let model = fixture.meta.model.as_deref()?;
    if !model_matches(model, ENRICHMENT_DEPENDENT_MODELS) {
        return None;
    }
    Some(format!(
        "model `{model}` needs a `history_reasoning` overlay that no fixture field pins; \
         replay cannot tell a captured `Preserve` from a captured `Auto`",
    ))
}

static ANTHROPIC_INGRESS: AnthropicIngress = AnthropicIngress;
static OPENAI_INGRESS: OpenAiIngress = OpenAiIngress;
static OPENAI_RESPONSES_INGRESS: ResponsesIngress = ResponsesIngress;

/// Resolve `meta.ingress_kind` to the adapter that parsed the captured
/// inbound body. The rig writes the `IngressAdapter::id()` vocabulary
/// verbatim, so this is a lookup and not a mapping table.
///
/// `Ok(None)` for the EMPTY value, which the meta contract uses for "the
/// capture could not observe the ingress token" -- the caller skips that
/// fixture with a reason. An unpinned fixture cannot be recaptured, and
/// the loader's stance on an unpinned field is to refuse the individual
/// fixture, not the corpus; defaulting it to `anthropic` would be a
/// silent wrong answer for a fixture captured on any other dialect.
///
/// An unknown NON-empty value is a fixture-authoring bug or a vocabulary
/// drift and fails closed naming the value, matching
/// `replay_egress.rs::normalize_for_kind`'s treatment of `provider_kind`.
pub fn ingress_for_kind(kind: &str) -> Result<Option<&'static dyn IngressAdapter>, String> {
    match kind {
        "" => Ok(None),
        "anthropic" => Ok(Some(&ANTHROPIC_INGRESS)),
        "openai" => Ok(Some(&OPENAI_INGRESS)),
        "openai-responses" => Ok(Some(&OPENAI_RESPONSES_INGRESS)),
        other => Err(format!("unknown ingress_kind `{other}`")),
    }
}

/// Parse a fixture's captured inbound request through the ingress the
/// fixture was captured on. `Ok(None)` when the fixture pins no
/// `ingress_kind`; the caller turns that into a skip. A parse failure
/// reports the adapter and [`error_class`] only.
pub fn parse_fixture_canonical(fixture: &Fixture) -> Result<Option<ChatRequest>, String> {
    let Some(ingress) = ingress_for_kind(&fixture.meta.ingress_kind)? else {
        return Ok(None);
    };
    let headers = headers_from_pairs(&fixture.ingress_request_headers);
    let canonical = ingress
        .parse_request(
            &headers,
            &serde_json::to_vec(&fixture.ingress_request).expect("wire serializes"),
        )
        .map_err(|e| {
            format!(
                "{} ingress parse_request failed: {}",
                ingress.id(),
                error_class(&e)
            )
        })?;
    Ok(Some(canonical))
}

/// Skip reason for a fixture that pins no `ingress_kind`. One phrasing
/// shared by both drivers so the two cannot describe the same skip
/// differently.
pub fn unpinned_ingress_skip_reason() -> String {
    "meta.ingress_kind is empty; the capture did not observe the ingress dialect".to_string()
}

// ---------------------------------------------------------------------------
// Bounded divergence reporting
// ---------------------------------------------------------------------------

/// Longest string value echoed VERBATIM into a failure message.
///
/// A replay failure's diagnostic is the PATH and the KIND; the value is
/// corroboration. Captured fixtures are real prompt traffic -- third-party
/// source, addresses, whatever the operator was working on -- and a test
/// log is not a confidential sink: it lands in CI output, terminal
/// scrollback, and pasted bug reports. Echoing a whole subtree turned one
/// failing fixture into a six-figure-byte log line dumping content
/// unrelated to the wire shape under test.
///
/// A string longer than this is reported by LENGTH ONLY -- never as a
/// prefix. A truncated prefix is still disclosure (the leading bytes of a
/// prompt are exactly the system preamble), so the cap is a gate on
/// whether the value prints at all, not a substring length. Short values
/// are the ones where the value IS the diagnostic (`"sonnet"` vs
/// `"claude-sonnet-4-5"`), and those are wire identifiers, not prose.
const MAX_VERBATIM_VALUE_CHARS: usize = 48;

/// Maximum divergences enumerated per fixture. A body-wide misalignment
/// produces one per element; the first handful identify the transform,
/// and the tail is noise. The full count is always reported.
///
/// TRIAGE WARNING: on a fixture that hits this cap the log shows only the
/// leading divergences, so the log is NOT a complete inventory of which
/// PATH CLASSES a fixture diverges on -- a class that appears only past
/// the fifth divergence is invisible there. Counting classes by grepping
/// the log therefore undercounts. Per-class triage reads the fixtures and
/// calls [`bounded_body_diff`]'s underlying `diff_all` directly, which
/// returns the full set. The cap bounds the LOG, not the comparison.
const MAX_DIVERGENCES_REPORTED: usize = 5;

/// Terminal path segments whose values are wire IDENTIFIERS or enums --
/// never caller prose -- and are therefore safe to echo verbatim when
/// short.
///
/// An ALLOWLIST, deliberately, because the alternative fails open: a
/// denylist of prose-bearing names prints any field it has not heard of,
/// and a captured body carries forward-compat keys nobody enumerated
/// (`provider_extras` sweeps whatever the client sent). A wire-shape
/// divergence on a field outside this list is still fully diagnosable
/// from its path, kind, and value shape.
const VERBATIM_SAFE_LEAF_SEGMENTS: &[&str] = &[
    "model",
    "role",
    "type",
    "effort",
    "stream",
    "name",
    "id",
    "stop_reason",
    "finish_reason",
    "object",
    "format",
    "anthropic_version",
    "service_tier",
];

/// Whether a divergence path's value may be echoed verbatim. Reads the
/// LAST path segment (the leaf field name), with array indices stripped,
/// so `messages[3].role` is judged as `role`.
fn is_verbatim_safe_path(path: &str) -> bool {
    let leaf = path.rsplit('.').next().unwrap_or(path);
    let leaf = leaf.split('[').next().unwrap_or(leaf);
    VERBATIM_SAFE_LEAF_SEGMENTS.contains(&leaf.to_ascii_lowercase().as_str())
}

/// Render one side of a divergence as its TYPE plus a size measure.
///
/// Containers NEVER render their contents -- an object shows its key count
/// and names, an array its length. A scalar renders its value only when its
/// leaf field is on [`VERBATIM_SAFE_LEAF_SEGMENTS`]: a number or bool off
/// the allowlist reports its type only (a captured number can be an account
/// id as easily as a limit), and a string additionally must be short (per
/// [`MAX_VERBATIM_VALUE_CHARS`]), otherwise it reports length only.
/// Object KEYS are wire field names rather than payload, so naming a few
/// aids diagnosis without echoing content.
fn summarize_value(value: Option<&Value>, allow_verbatim: bool) -> String {
    let Some(value) = value else {
        return "<absent>".to_string();
    };
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) if allow_verbatim => format!("bool({b})"),
        Value::Bool(_) => "bool(elided)".to_string(),
        Value::Number(n) if allow_verbatim => format!("number({n})"),
        Value::Number(_) => "number(elided)".to_string(),
        Value::String(s) => {
            let len = s.chars().count();
            if allow_verbatim && len <= MAX_VERBATIM_VALUE_CHARS {
                format!("string(len={len}, {s:?})")
            } else {
                format!("string(len={len}, elided)")
            }
        }
        Value::Array(a) => format!("array(len={})", a.len()),
        Value::Object(o) => {
            let mut keys: Vec<&str> = o.keys().map(String::as_str).take(4).collect();
            if o.len() > keys.len() {
                keys.push("...");
            }
            format!("object(keys={}, [{}])", o.len(), keys.join(", "))
        }
    }
}

/// Both sides of a divergence, value-bounded under the same caps the
/// failure summary uses: `(actual, expected)`. Also backs
/// `Divergence`'s `Debug`, so `{:?}` is bounded too.
pub(super) fn summarize_sides(divergence: &Divergence) -> (String, String) {
    let verbatim = is_verbatim_safe_path(&divergence.path);
    (
        summarize_value(divergence.actual(), verbatim),
        summarize_value(divergence.expected(), verbatim),
    )
}

/// One-line, value-bounded rendering of a divergence: full path, full
/// kind, summarized sides.
fn summarize_divergence(divergence: &Divergence) -> String {
    let noun = if divergence.path.ends_with(']') {
        "element mismatch"
    } else {
        "key mismatch"
    };
    let path = if divergence.path.is_empty() {
        "<root>"
    } else {
        &divergence.path
    };
    let (actual, expected) = summarize_sides(divergence);
    match divergence.kind {
        DivergenceKind::Changed => {
            format!("value mismatch at {path}: actual={actual}, expected={expected}")
        }
        DivergenceKind::Added => {
            format!("{noun} at {path}: present in actual only, actual={actual}")
        }
        DivergenceKind::Removed => {
            format!("{noun} at {path}: present in expected only, expected={expected}")
        }
    }
}

/// Compare two bodies and return a bounded failure summary, or `None`
/// when they agree structurally.
///
/// Deliberately NOT `assert_json_equal_structural_verbose`: that renders both
/// sides in full via `render_verbose`, which is what leaked whole prompt bodies
/// into the log. This drives the same `diff_all` walk and formats the
/// result under the caps above. The path and kind survive intact -- they
/// are the diagnostic and carry no payload.
pub fn bounded_body_diff(
    actual: &Value,
    expected: &Value,
    ignore_paths: &[&str],
) -> Option<String> {
    let divergences = diff_all(actual, expected, ignore_paths);
    if divergences.is_empty() {
        return None;
    }
    let shown: Vec<String> = divergences
        .iter()
        .take(MAX_DIVERGENCES_REPORTED)
        .map(summarize_divergence)
        .collect();
    let mut summary = format!("{} divergence(s)", divergences.len());
    if divergences.len() > shown.len() {
        summary.push_str(&format!(" (first {} shown)", shown.len()));
    }
    summary.push_str(": ");
    summary.push_str(&shown.join("; "));
    Some(summary)
}

// ---------------------------------------------------------------------------
// System-turn lift detection
// ---------------------------------------------------------------------------

/// Paths whose divergence indicates the system-turn lift rather than a
/// wire-shape regression. The lift removes `role:"system"` turns from the
/// middle of `messages[]`, which positional array pairing reports at
/// `messages[N]` and every path beneath it.
fn is_messages_path(path: &str) -> bool {
    path == "messages" || path.starts_with("messages[")
}

/// Whether EVERY divergence between the two bodies falls inside
/// `messages[]`, i.e. the fixture's only unexplained difference is the
/// one the system-turn lift produces.
///
/// The lift's normalizer is not built here (it is the conservation
/// harness's surface, and `json_diff`'s own docs spell out why it must be
/// a pre-diff transform on the caller's inputs rather than a whitelist).
/// Until it exists this driver cannot distinguish a lift-shifted array
/// from a real `messages[]` regression, so it declines to judge the
/// fixture instead of asserting a comparison it knows is misaligned.
///
/// Scoped deliberately narrowly: a divergence ANYWHERE outside
/// `messages[]` still fails, so a `model` or `output_config` regression is
/// never swallowed by a fixture that also happens to be lift-affected.
///
/// That narrowness decides most of the corpus. Measured on the
/// anthropic-ingress lane, 133 of 250 fixtures diverge only inside
/// `messages[]` and skip here; the other 115 carry a `model` or
/// `output_config` divergence alongside and fail. Multi-class fixtures are
/// the norm rather than the exception, so widening this predicate to
/// "diverges at all in `messages[]`" would mute the majority of the real
/// findings -- see the divergence-class list in `docs/REPLAY-FIXTURES.md`.
pub fn diverges_only_in_messages(actual: &Value, expected: &Value, ignore_paths: &[&str]) -> bool {
    let divergences = diff_all(actual, expected, ignore_paths);
    !divergences.is_empty() && divergences.iter().all(|d| is_messages_path(&d.path))
}

/// Skip reason naming the prerequisite a lift-affected fixture is waiting
/// on. Names the missing normalizer explicitly so the skip reads as a
/// blocked assertion, never as a pass.
pub fn system_turn_lift_skip_reason(divergence_count: usize) -> String {
    format!(
        "all {divergence_count} divergence(s) are inside messages[]; the system-turn lift \
         shifts array positions and the pre-diff normalizer that realigns them is not yet \
         implemented, so this fixture's body cannot be compared",
    )
}

/// Count divergences for the skip-reason message. Separate from
/// [`diverges_only_in_messages`] so the reason can report the real number
/// rather than a recomputed guess.
pub fn divergence_count(actual: &Value, expected: &Value, ignore_paths: &[&str]) -> usize {
    diff_all(actual, expected, ignore_paths).len()
}
