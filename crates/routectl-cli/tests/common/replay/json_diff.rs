//! Structural JSON comparator + header bag comparator. Both return
//! [`crate::common::replay::DiffMessage`] on mismatch so test output
//! reads the same shape.

use std::collections::BTreeSet;

use serde_json::Value;

use super::DiffMessage;
use super::harness::{bounded_path, summarize_sides};
use super::vocabulary::header_name_label;

/// One step from a parent JSON value to a child, as the [`diff_all`] walk
/// took it. The walk records these alongside the flattened `path` string
/// because an object key may itself contain `.`, `[` or `]`, so the string
/// cannot be split back into the steps that produced it.
///
/// `Debug` shows a key by its length only, since a key is captured data.
#[derive(Clone, PartialEq, Eq)]
pub enum Segment {
    /// An object member, by its literal key.
    Key(String),
    /// An array element, by position.
    Index(usize),
}

impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(key) => write!(f, "Key(len={})", key.chars().count()),
            Self::Index(i) => write!(f, "Index({i})"),
        }
    }
}

/// One structural difference between an actual and an expected JSON
/// value, located by the dot/bracket `path` convention documented on
/// [`diff_all`] and by the structural [`Segment`]s the walk recorded.
/// `path` is the identity every matcher, baseline and ignore list keys on;
/// the segments are what the bounded renderer reads, so no display
/// decision depends on how a key happens to be spelled.
///
/// `actual` / `expected` carry the value from the side(s) that has it:
/// [`DivergenceKind::Added`] fills only `actual`,
/// [`DivergenceKind::Removed`] fills only `expected`, and
/// [`DivergenceKind::Changed`] fills both.
///
/// Equality compares `path`, `kind` and both sides, never the segments:
/// a walked divergence equals one built by [`Divergence::new`] at the
/// same flattened path. `path` is read-only, so it cannot drift from the
/// segments the renderer reads.
///
/// There is deliberately no `Display`, and `Debug` is bounded (it renders
/// the location and each side through the same renderer
/// `bounded_body_diff` uses), so `{:?}` on a captured-body divergence
/// prints no captured key or value outside the protocol vocabulary.
/// [`Divergence::render_verbose`] is the only full-value rendering, and a
/// caller must select it by name.
#[derive(Clone)]
pub struct Divergence {
    path: String,
    pub kind: DivergenceKind,
    segments: Vec<Segment>,
    actual: Option<Value>,
    expected: Option<Value>,
}

impl Divergence {
    /// A divergence at a flattened `path`. With no walk to record its
    /// steps, the whole path is kept as ONE key segment, so the renderer
    /// shows it only if the entire string is a recognized top-level key.
    pub fn new(
        path: impl Into<String>,
        kind: DivergenceKind,
        actual: Option<Value>,
        expected: Option<Value>,
    ) -> Self {
        let path = path.into();
        let segments = if path.is_empty() {
            Vec::new()
        } else {
            vec![Segment::Key(path.clone())]
        };
        Self {
            path,
            kind,
            segments,
            actual,
            expected,
        }
    }

    /// The flattened dot/bracket path every matcher, baseline and ignore
    /// list keys on.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The structural steps from the compared root to this divergence.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// The actual-side value, when that side has one.
    pub const fn actual(&self) -> Option<&Value> {
        self.actual.as_ref()
    }

    /// The expected-side value, when that side has one.
    pub const fn expected(&self) -> Option<&Value> {
        self.expected.as_ref()
    }

    /// The one-line form the comparator's own failure messages use, with
    /// both sides rendered in FULL. Unbounded: never route captured-body
    /// divergences through this.
    pub fn render_verbose(&self) -> String {
        format_divergence(self).0
    }
}

impl PartialEq for Divergence {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.kind == other.kind
            && self.actual == other.actual
            && self.expected == other.expected
    }
}

impl Eq for Divergence {}

impl std::fmt::Debug for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (actual, expected) = summarize_sides(self);
        f.debug_struct("Divergence")
            .field("path", &format_args!("{}", bounded_path(self)))
            .field("kind", &self.kind)
            .field("actual", &format_args!("{actual}"))
            .field("expected", &format_args!("{expected}"))
            .finish()
    }
}

/// Which side of the comparison a [`Divergence`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivergenceKind {
    /// Present on the actual side only.
    Added,
    /// Present on the expected side only.
    Removed,
    /// Present on both sides with different values.
    Changed,
}

/// Walk two JSON values and return EVERY structural divergence between
/// them, not just the first. Object key order is irrelevant; array
/// element order is significant. Subtrees whose path matches one of
/// `ignore_paths` are excluded from the comparison, including from key
/// membership (see the comment inside `walk_objects`).
///
/// Path syntax: root-level object keys are named without a leading dot
/// (e.g. `"model"`); nested keys are joined with `.` (e.g.
/// `"usage.input_tokens"`); array indices use bracket notation (e.g.
/// `"messages[0].role"`). The empty path denotes the root.
///
/// # Array length
///
/// There is no length-specific kind and no [`DivergenceKind::Changed`]
/// on the array path itself. A length difference is reported as one
/// membership divergence PER SURPLUS ELEMENT, at that element's indexed
/// path: a longer actual side yields [`DivergenceKind::Added`] at
/// `arr[i]`, a longer expected side yields
/// [`DivergenceKind::Removed`]. Elements present on both sides are
/// still compared, so a length change never suppresses the
/// element-level divergences underneath it. Consumers therefore see
/// which elements went missing rather than only that a count moved.
///
/// # Result ordering
///
/// Divergences arrive in TRAVERSAL order: depth-first, and lexicographic
/// only among the keys of one object (array indices ascend). This is not
/// a global sort of the path strings. Sibling keys `a` (an object holding
/// `z`) and `a-b` emit `["a.z", "a-b"]`, because `a` sorts before `a-b`
/// at their shared level and `a`'s subtree is walked before moving on; a
/// global sort would give `["a-b", "a.z"]` since `-` (0x2D) precedes `.`
/// (0x2E). Ordering is deterministic, so a consumer may assert an exact
/// path vector -- but it must order its expectation by traversal, not by
/// `sort()`.
///
/// # Why a set and not the first mismatch
///
/// Reporting one mismatch makes a per-path whitelist unsound. The only
/// thing `ignore_paths` can express is "exclude this whole subtree", so
/// a conservation whitelist layered on a first-mismatch comparator would
/// have to exclude `.messages` wholesale -- and `.messages` dominates a
/// captured request body by bytes. Every real wire loss sitting behind
/// the first whitelisted divergence would be structurally invisible. A
/// complete divergence set lets a consumer account for each path
/// individually and fail on the ones it cannot explain.
///
/// # Array pairing is POSITIONAL -- normalize element removals away, do
/// not whitelist them
///
/// Elements are paired by index, so removing one element from the MIDDLE
/// of an array shifts every element after it and reports as a divergence
/// at each subsequent index. Whitelisting such a transform per index is
/// not viable: the dominant real transform (the system-turn lift) removes
/// turns from the middle of `.messages`, leaving almost no message pair
/// aligned, so one explained transform would emit a divergence for nearly
/// every element and the whitelist would have to cover essentially the
/// whole array -- muting the very subtree this comparator exists to keep
/// visible.
///
/// A caller with a known element-removing transform therefore applies it
/// to its own inputs BEFORE calling `diff_all`, and diffs the normalized
/// pair. There is deliberately no normalization hook here: normalization
/// is the caller's domain knowledge, and a pre-diff `Value` transform
/// needs no API from the comparator. Applying the system-turn removal to
/// the ingress side first realigns the arrays element-for-element in 238
/// of 250 corpus fixtures -- every fixture the lift touched -- with zero
/// residual divergences; the
/// `diff_all_returns_empty_after_the_caller_normalizes_away_a_middle_removal`
/// test pins that pattern.
///
/// ## Other count-changing transforms a normalizer must weigh
///
/// Reachability differs per lane, so a normalizer is only correct for the
/// lane it was measured on. On the anthropic-ingress lane, against the
/// current corpus:
///
/// - **Only the LEADING run of system turns is lifted** on a lane that
///   accepts an in-message system turn (`resolve_system_turn_policy`,
///   `anthropic_api/request.rs`), and only when no canonical `system`
///   ships. Every later system turn rides the wire in place (on the
///   Anthropic ingress always), so a fixture whose later turns stayed on
///   the wire would get a misalignment INTRODUCED by removing them from the
///   ingress side. Re-derive this before trusting a system-turn normalizer,
///   do not assume it still holds.
/// - **Unsigned-thinking stripping can drop whole turns**
///   (`anthropic_api/messages.rs:248-250`). The corpus does carry
///   thinking blocks, but none was observed dropping a turn, so a
///   normalizer for it would be unexercised on the present corpus.
/// - **Tool-run folding CANNOT fire on this lane**
///   (`collect_tool_run`, `anthropic_api/messages.rs:1366-1370`) even
///   though it folds N consecutive `Role::Tool` turns into one. `Role::Tool`
///   is the OpenAI-shaped canonical form; on anthropic ingress tool
///   results ride as `tool_result` content blocks inside user turns, and
///   `role=tool` turns do not occur anywhere in the corpus. A normalizer
///   for it would be dead config that no fixture exercises.
///
/// Each bullet is an OBSERVATION over a per-contributor corpus, not a
/// settled invariant: re-derive it against the fixtures at hand before
/// relying on it.
pub fn diff_all(actual: &Value, expected: &Value, ignore_paths: &[&str]) -> Vec<Divergence> {
    let mut out = Vec::new();
    let mut at = Location {
        path: String::new(),
        segments: Vec::new(),
    };
    walk(actual, expected, &mut at, ignore_paths, &mut out);
    out
}

/// Compare two JSON values for structural equality, reporting the FIRST
/// divergence [`diff_all`] finds. Semantics and path syntax are
/// [`diff_all`]'s; this is only a different presentation of the same
/// walk.
pub fn assert_json_equal_structural_verbose(
    actual: &Value,
    expected: &Value,
    ignore_paths: &[&str],
) -> Result<(), DiffMessage> {
    match diff_all(actual, expected, ignore_paths).first() {
        None => Ok(()),
        Some(divergence) => Err(format_divergence(divergence)),
    }
}

fn format_divergence(divergence: &Divergence) -> DiffMessage {
    let path = display_path(&divergence.path);
    // An indexed path names an array element, not an object key, so a
    // surplus element must not read as a key mismatch.
    let noun = if divergence.path.ends_with(']') {
        "element mismatch"
    } else {
        "key mismatch"
    };
    let text = match divergence.kind {
        DivergenceKind::Changed => format!(
            "value mismatch at {}: actual={}, expected={}",
            path,
            render_side(divergence.actual.as_ref()),
            render_side(divergence.expected.as_ref())
        ),
        DivergenceKind::Added => format!(
            "{noun} at {}: present in actual only, actual={}",
            path,
            render_side(divergence.actual.as_ref())
        ),
        DivergenceKind::Removed => format!(
            "{noun} at {}: present in expected only, expected={}",
            path,
            render_side(divergence.expected.as_ref())
        ),
    };
    DiffMessage(text)
}

fn render_side(value: Option<&Value>) -> String {
    value.map_or_else(|| "<absent>".to_string(), ToString::to_string)
}

/// Where the walk currently stands: the flattened path every consumer keys
/// on, and the structural steps that produced it.
struct Location {
    path: String,
    segments: Vec<Segment>,
}

impl Location {
    /// Run `f` one step below the current location, restoring it after.
    fn descend<R>(&mut self, segment: Segment, f: impl FnOnce(&mut Self) -> R) -> R {
        let parent_len = self.path.len();
        match &segment {
            Segment::Key(key) => {
                if !self.path.is_empty() {
                    self.path.push('.');
                }
                self.path.push_str(key);
            }
            Segment::Index(i) => self.path.push_str(&format!("[{i}]")),
        }
        self.segments.push(segment);
        let result = f(self);
        self.segments.pop();
        self.path.truncate(parent_len);
        result
    }

    fn divergence(
        &self,
        kind: DivergenceKind,
        actual: Option<&Value>,
        expected: Option<&Value>,
    ) -> Divergence {
        Divergence {
            path: self.path.clone(),
            kind,
            segments: self.segments.clone(),
            actual: actual.cloned(),
            expected: expected.cloned(),
        }
    }
}

fn walk(
    actual: &Value,
    expected: &Value,
    at: &mut Location,
    ignore_paths: &[&str],
    out: &mut Vec<Divergence>,
) {
    if !at.path.is_empty() && ignore_paths.contains(&at.path.as_str()) {
        return;
    }
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => walk_objects(a, e, at, ignore_paths, out),
        (Value::Array(a), Value::Array(e)) => walk_arrays(a, e, at, ignore_paths, out),
        (a, e) if a == e => {}
        (a, e) => out.push(at.divergence(DivergenceKind::Changed, Some(a), Some(e))),
    }
}

fn walk_objects(
    a: &serde_json::Map<String, Value>,
    e: &serde_json::Map<String, Value>,
    at: &mut Location,
    ignore_paths: &[&str],
    out: &mut Vec<Divergence>,
) {
    // Filter out keys whose dot-path matches an ignore entry. The
    // semantics of `ignore_paths` are "this subtree is not part of the
    // comparison" -- which has to apply to KEY MEMBERSHIP too, not
    // just to descendant value comparison. Per-provider body flips
    // (e.g. anthropic-api stripping `anthropic_beta`, openai-compat
    // injecting `stream_options`) make a key appear on exactly one
    // side of the diff; the test driver legitimately wants to ignore
    // those without flagging the absence as a key mismatch.
    let key_in_scope =
        |key: &str| -> bool { !ignore_paths.contains(&child_path(&at.path, key).as_str()) };
    let keys: BTreeSet<&String> = a
        .keys()
        .chain(e.keys())
        .filter(|k| key_in_scope(k))
        .collect();
    for k in keys {
        at.descend(Segment::Key(k.clone()), |at| match (a.get(k), e.get(k)) {
            (Some(av), Some(ev)) => walk(av, ev, at, ignore_paths, out),
            (Some(av), None) => out.push(at.divergence(DivergenceKind::Added, Some(av), None)),
            (None, Some(ev)) => {
                out.push(at.divergence(DivergenceKind::Removed, None, Some(ev)));
            }
            (None, None) => unreachable!("key came from one of the two maps"),
        });
    }
}

fn walk_arrays(
    a: &[Value],
    e: &[Value],
    at: &mut Location,
    ignore_paths: &[&str],
    out: &mut Vec<Divergence>,
) {
    for i in 0..a.len().max(e.len()) {
        at.descend(Segment::Index(i), |at| {
            if ignore_paths.contains(&at.path.as_str()) {
                return;
            }
            match (a.get(i), e.get(i)) {
                (Some(av), Some(ev)) => walk(av, ev, at, ignore_paths, out),
                (Some(av), None) => out.push(at.divergence(DivergenceKind::Added, Some(av), None)),
                (None, Some(ev)) => {
                    out.push(at.divergence(DivergenceKind::Removed, None, Some(ev)));
                }
                (None, None) => unreachable!("index is below the longer of the two lengths"),
            }
        });
    }
}

fn child_path(current_path: &str, key: &str) -> String {
    if current_path.is_empty() {
        key.to_string()
    } else {
        format!("{current_path}.{key}")
    }
}

const fn display_path(p: &str) -> &str {
    if p.is_empty() { "<root>" } else { p }
}

// ---------------------------------------------------------------------
// Header bag comparator
// ---------------------------------------------------------------------

/// Header names allowed to differ silently. Comparison is
/// case-insensitive on the header NAME; the value is what we skip.
pub const DEFAULT_HEADER_ALLOW_SKIP: &[&str] = &[
    "authorization",
    "x-api-key",
    "x-amz-security-token",
    "x-amz-date",
    "x-amz-content-sha256",
    "user-agent",
];

/// Compare two header bag lists. Each pair is matched by
/// case-insensitive name; if both sides agree on a header, values
/// must match. Headers whose lowercased name appears in `allow_skip`
/// are exempt.
///
/// The failure message names a header only when it is on the standard
/// list ([`header_name_label`]) and describes each value by length alone.
pub fn assert_headers_equal(
    actual: &[(String, String)],
    expected: &[(String, String)],
    allow_skip: &[&str],
) -> Result<(), DiffMessage> {
    let allow: BTreeSet<String> = allow_skip.iter().map(|s| s.to_ascii_lowercase()).collect();
    let actual_map = headers_to_map(actual);
    let expected_map = headers_to_map(expected);

    let names: BTreeSet<&String> = actual_map.keys().chain(expected_map.keys()).collect();
    for name in names {
        if allow.contains(name) {
            continue;
        }
        match (actual_map.get(name), expected_map.get(name)) {
            (Some(a), Some(e)) if a == e => {}
            (Some(a), Some(e)) => {
                return Err(DiffMessage(format!(
                    "header value mismatch on {}: actual={}, expected={}",
                    header_name_label(name),
                    redact_for_diff(a),
                    redact_for_diff(e)
                )));
            }
            (Some(_), None) => {
                return Err(DiffMessage(format!(
                    "header {} present in actual, missing from expected",
                    header_name_label(name)
                )));
            }
            (None, Some(_)) => {
                return Err(DiffMessage(format!(
                    "header {} present in expected, missing from actual",
                    header_name_label(name)
                )));
            }
            (None, None) => unreachable!(),
        }
    }
    Ok(())
}

fn headers_to_map(pairs: &[(String, String)]) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for (name, value) in pairs {
        out.insert(name.to_ascii_lowercase(), value.clone());
    }
    out
}

/// A header value for diff output: its length only. No prefix, whatever
/// the header: a credential, a session id or a client-chosen value is
/// readable from its opening characters.
fn redact_for_diff(value: &str) -> String {
    format!("<value>(len={})", value.chars().count())
}
