//! Structural JSON comparator + header bag comparator. Both return
//! [`crate::common::replay::DiffMessage`] on mismatch so test output
//! reads the same shape.

use std::collections::BTreeSet;

use serde_json::Value;

use super::DiffMessage;
use super::harness::summarize_sides;

/// One structural difference between an actual and an expected JSON
/// value, located by the dot/bracket `path` convention documented on
/// [`diff_all`].
///
/// `actual` / `expected` carry the value from the side(s) that has it:
/// [`DivergenceKind::Added`] fills only `actual`,
/// [`DivergenceKind::Removed`] fills only `expected`, and
/// [`DivergenceKind::Changed`] fills both.
///
/// There is deliberately no `Display`, and `Debug` is value-bounded (it
/// renders each side through the same summarizer `bounded_body_diff`
/// uses), so `{:?}` on a captured-body divergence cannot dump a prompt.
/// [`Divergence::render_verbose`] is the only full-value rendering, and a
/// caller must select it by name.
#[derive(Clone, PartialEq, Eq)]
pub struct Divergence {
    pub path: String,
    pub kind: DivergenceKind,
    actual: Option<Value>,
    expected: Option<Value>,
}

impl Divergence {
    pub fn new(
        path: impl Into<String>,
        kind: DivergenceKind,
        actual: Option<Value>,
        expected: Option<Value>,
    ) -> Self {
        Self {
            path: path.into(),
            kind,
            actual,
            expected,
        }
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

impl std::fmt::Debug for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (actual, expected) = summarize_sides(self);
        f.debug_struct("Divergence")
            .field("path", &self.path)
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
    walk(actual, expected, "", ignore_paths, &mut out);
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

fn walk(
    actual: &Value,
    expected: &Value,
    current_path: &str,
    ignore_paths: &[&str],
    out: &mut Vec<Divergence>,
) {
    if !current_path.is_empty() && ignore_paths.contains(&current_path) {
        return;
    }
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => walk_objects(a, e, current_path, ignore_paths, out),
        (Value::Array(a), Value::Array(e)) => walk_arrays(a, e, current_path, ignore_paths, out),
        (a, e) if a == e => {}
        (a, e) => out.push(Divergence {
            path: current_path.to_string(),
            kind: DivergenceKind::Changed,
            actual: Some(a.clone()),
            expected: Some(e.clone()),
        }),
    }
}

fn walk_objects(
    a: &serde_json::Map<String, Value>,
    e: &serde_json::Map<String, Value>,
    current_path: &str,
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
        |key: &str| -> bool { !ignore_paths.contains(&child_path(current_path, key).as_str()) };
    let keys: BTreeSet<&String> = a
        .keys()
        .chain(e.keys())
        .filter(|k| key_in_scope(k))
        .collect();
    for k in keys {
        let next = child_path(current_path, k);
        match (a.get(k), e.get(k)) {
            (Some(av), Some(ev)) => walk(av, ev, &next, ignore_paths, out),
            (Some(av), None) => out.push(Divergence {
                path: next,
                kind: DivergenceKind::Added,
                actual: Some(av.clone()),
                expected: None,
            }),
            (None, Some(ev)) => out.push(Divergence {
                path: next,
                kind: DivergenceKind::Removed,
                actual: None,
                expected: Some(ev.clone()),
            }),
            (None, None) => unreachable!("key came from one of the two maps"),
        }
    }
}

fn walk_arrays(
    a: &[Value],
    e: &[Value],
    current_path: &str,
    ignore_paths: &[&str],
    out: &mut Vec<Divergence>,
) {
    for i in 0..a.len().max(e.len()) {
        let next = format!("{current_path}[{i}]");
        if ignore_paths.contains(&next.as_str()) {
            continue;
        }
        match (a.get(i), e.get(i)) {
            (Some(av), Some(ev)) => walk(av, ev, &next, ignore_paths, out),
            (Some(av), None) => out.push(Divergence {
                path: next,
                kind: DivergenceKind::Added,
                actual: Some(av.clone()),
                expected: None,
            }),
            (None, Some(ev)) => out.push(Divergence {
                path: next,
                kind: DivergenceKind::Removed,
                actual: None,
                expected: Some(ev.clone()),
            }),
            (None, None) => unreachable!("index is below the longer of the two lengths"),
        }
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
                    name,
                    redact_for_diff(a),
                    redact_for_diff(e)
                )));
            }
            (Some(_), None) => {
                return Err(DiffMessage(format!(
                    "header {name} present in actual, missing from expected"
                )));
            }
            (None, Some(_)) => {
                return Err(DiffMessage(format!(
                    "header {name} present in expected, missing from actual"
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

/// Redact a header value for diff output: keep the first 6 characters
/// plus a length tag. Any token longer than the prefix stays
/// unreadable in CI logs even when the comparator screams.
fn redact_for_diff(value: &str) -> String {
    let prefix: String = value.chars().take(6).collect();
    format!("{}...(len={})", prefix, value.chars().count())
}
