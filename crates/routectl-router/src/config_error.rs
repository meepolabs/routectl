//! The single production `Config` parse funnel plus a did-you-mean
//! enhancer for its "unknown field" / "unknown variant" errors.
//!
//! `toml` 1.x's error `Display` already carries the source line, a caret,
//! and serde's `unknown field `X`, expected one of `a`, `b`` candidate
//! list. The enhancer reads the offending token and the candidate list
//! back out of that rendered message, scores each candidate against the
//! token, and appends a `did you mean `Y`?` line for the closest match.
//! There is deliberately NO second field-name registry: the candidate
//! list is exactly the one serde already emitted, so it cannot drift from
//! the real struct fields.
//!
//! WHY parse the Display string rather than a structured error: the
//! candidate list lives only in serde's message text (toml exposes no
//! typed accessor for it), and threading `Spanned`/custom visitors through
//! the whole `Config` tree was rejected as disproportionate for an
//! error-presentation feature. On any message that does not match the
//! expected shape, or when no candidate scores close enough, the original
//! `Display` string is returned UNCHANGED -- never a new error class.
//!
//! An unknown key also gains a line naming it and its table, because the
//! caret of a `[providers.X]` refusal points at the table header, not the
//! key. That line never holds a value, and withholds a key name
//! [`is_showable_key`] refuses: a secret can sit in key position.
//!
//! A value of the wrong type or shape gains a line naming the fixed table it
//! stands in, and no name the operator chose.

use crate::class_policy::ConfigFailureClass;
use crate::config::{Config, shown_key_path};
use crate::config_path::{fixed_prefix_len, is_config_field_name};

/// Minimum `jaro_winkler` similarity for a candidate to be offered as a
/// suggestion. Below this, the token is treated as too far from every
/// known field/variant to guess at, and no suggestion is appended.
const SUGGESTION_THRESHOLD: f64 = 0.7;

/// Longest key name [`is_showable_key`] accepts by its shape.
const MAX_SHOWN_KEY_CHARS: usize = 40;

/// Shown in place of a key name [`is_showable_key`] refuses.
pub const WITHHELD_KEY: &str = "(name withheld)";

/// Starts the line that names, in backticks, the table of a rejected value.
pub const REJECTED_VALUE_TABLE: &str = "the rejected value is in table ";

/// Whether `clause` is the parser's report of a value whose type or shape no
/// field accepts.
pub fn is_rejected_value(clause: &str) -> bool {
    clause.starts_with("invalid type: ")
        || clause.starts_with("invalid value: ")
        || clause == "wanted string or table"
        || clause
            .strip_prefix("data did not match any variant of untagged enum ")
            .is_some_and(|name| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
}

/// Whether the name of a key in a config error may be printed: it is made of
/// at most 40 lower-case ASCII letters and `_`, or it is exactly a name the
/// config itself defines (a field of a fixed table, a `[retry.classes]`
/// class). Any other name with a digit, a capital, a hyphen or another
/// character fails. Judges one key segment, not a dotted path.
pub fn is_showable_key(key: &str) -> bool {
    has_field_shape(key) || is_config_field_name(key) || ConfigFailureClass::is_config_name(key)
}

fn has_field_shape(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_SHOWN_KEY_CHARS
        && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Parse `text` into a [`Config`], mapping any deserialize error through
/// `enhance_unknown_field_error` so an "unknown field"/"unknown variant"
/// failure gains a `did you mean` hint when a close field name exists.
///
/// The single production config parse site funnels through here.
pub fn parse_config(text: &str) -> Result<Config, String> {
    toml::from_str::<Config>(text).map_err(|e| enhance_unknown_field_error(&e, text))
}

/// Render `err` and, when its message is serde's "unknown field" or
/// "unknown variant" shape with a candidate list, append a
/// `did you mean `Y`?` line naming the closest candidate, after a line naming
/// the key and its table when the token is a key of `text`. A rejected value
/// gains the line naming its table. Returns the original `Display` string
/// unchanged when no line applies.
fn enhance_unknown_field_error(err: &toml::de::Error, text: &str) -> String {
    let mut display = err.to_string();
    let suggestion = closest_candidate(&display);
    if let Some(line) = unknown_key_line(err, text).or_else(|| rejected_value_table_line(err)) {
        display = format!("{}\n{line}", display.trim_end());
    }
    if let Some(best) = suggestion {
        display.push_str(&format!("\n\ndid you mean `{best}`?"));
    }
    display
}

/// `unknown key `x` in `[table]``, when `err` refuses a key of `text`. `None`
/// for any other error. An unknown enum VALUE is one: its error path ends at
/// the field that holds it, which is no table.
fn unknown_key_line(err: &toml::de::Error, text: &str) -> Option<String> {
    let token_onwards = ["unknown field `", "unknown variant `"]
        .into_iter()
        .find_map(|marker| err.message().strip_prefix(marker))?;
    let root: toml::Table = toml::from_str(text).ok()?;
    let (path, table) = table_at(&root, &joined_key_path(err))?;
    let key = table
        .keys()
        .filter(|key| {
            token_onwards
                .strip_prefix(key.as_str())
                .is_some_and(|rest| rest.starts_with('`'))
        })
        .max_by_key(|key| key.len())?;
    let shown = if is_showable_key(key) {
        format!("`{key}`")
    } else {
        WITHHELD_KEY.to_string()
    };
    Some(if path.is_empty() {
        format!("unknown key {shown} at the top level")
    } else {
        format!("unknown key {shown} in `[{}]`", shown_key_path(&path))
    })
}

/// [`REJECTED_VALUE_TABLE`] and the leading fixed part of the table that holds
/// the value `err` rejects. `None` for any other error and for a value at the
/// top level.
fn rejected_value_table_line(err: &toml::de::Error) -> Option<String> {
    if !is_rejected_value(err.message()) {
        return None;
    }
    let path = joined_key_path(err);
    let (table, _key) = path.rsplit_once('.')?;
    let segments: Vec<&str> = table.split('.').collect();
    let fixed = &segments[..fixed_prefix_len(&segments)];
    (!fixed.is_empty()).then(|| format!("{REJECTED_VALUE_TABLE}`{}`", fixed.join(".")))
}

/// The dotted path `err` was raised at, empty at the top level.
/// `toml` renders that path only on an error detached from its input.
fn joined_key_path(err: &toml::de::Error) -> String {
    let mut detached = err.clone();
    detached.set_input(None);
    detached
        .to_string()
        .strip_prefix(err.message())
        .and_then(|rest| rest.strip_prefix("\nin `"))
        .and_then(|rest| rest.strip_suffix("`\n"))
        .unwrap_or_default()
        .to_string()
}

/// The table under `table` whose key segments join with `.` to `joined`, and
/// those segments. Walking the document keeps a quoted name holding a dot one
/// segment.
fn table_at<'t>(table: &'t toml::Table, joined: &str) -> Option<(Vec<&'t str>, &'t toml::Table)> {
    if joined.is_empty() {
        return Some((Vec::new(), table));
    }
    table.iter().find_map(|(key, value)| {
        let rest = joined.strip_prefix(key.as_str())?;
        let rest = if rest.is_empty() {
            rest
        } else {
            rest.strip_prefix('.')?
        };
        let (mut path, found) = table_at(value.as_table()?, rest)?;
        path.insert(0, key);
        Some((path, found))
    })
}

/// Extract the offending token + candidate list from `display` and return
/// the closest candidate when it scores at/above the threshold.
fn closest_candidate(display: &str) -> Option<String> {
    let (token, candidates) = extract_token_and_candidates(display)?;
    let (best_score, best) = candidates
        .into_iter()
        .map(|candidate| (strsim::jaro_winkler(&token, &candidate), candidate))
        .max_by(|(a, _), (b, _)| a.total_cmp(b))?;
    (best_score >= SUGGESTION_THRESHOLD).then_some(best)
}

/// Pull the offending token (`unknown field `X`` / `unknown variant `X``)
/// and the backtick-quoted candidate list that follows `expected` out of a
/// rendered toml/serde error message. Returns `None` when either marker is
/// absent or the candidate list is empty.
fn extract_token_and_candidates(display: &str) -> Option<(String, Vec<String>)> {
    // Anchor from the marker: toml embeds a verbatim source-line preview
    // BEFORE the "unknown field/variant" clause, and that preview can itself
    // contain the text "expected " (e.g. a value like "as expected value").
    // Searching from the marker keeps the preview out of the candidate scan.
    let (marker_pos, token) = ["unknown field `", "unknown variant `"]
        .into_iter()
        .find_map(|marker| {
            let pos = display.find(marker)?;
            let token = first_backtick_token_after(&display[pos..], marker)?;
            Some((pos, token))
        })?;

    let anchored = &display[marker_pos..];
    let expected_at = anchored.find("expected ")?;
    let candidates: Vec<String> = backtick_tokens(&anchored[expected_at..])
        .into_iter()
        .filter(|candidate| *candidate != token)
        .collect();
    if candidates.is_empty() {
        return None;
    }
    Some((token, candidates))
}

/// The text between the first backtick that follows `marker` and the next
/// backtick, or `None` when `marker` is absent or unterminated.
fn first_backtick_token_after(haystack: &str, marker: &str) -> Option<String> {
    let start = haystack.find(marker)? + marker.len();
    let rest = &haystack[start..];
    let end = rest.find('`')?;
    Some(rest[..end].to_string())
}

/// Every backtick-delimited token in `s`, in order. Used to read serde's
/// `expected one of `a`, `b`, `c`` candidate list.
fn backtick_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('`') else {
            break;
        };
        out.push(after_open[..close].to_string());
        rest = &after_open[close + 1..];
    }
    out
}

#[cfg(test)]
#[path = "config_error_unknown_key_tests.rs"]
mod unknown_key_tests;

#[cfg(test)]
mod tests {
    use super::parse_config;

    /// An unknown field within a known table gains a suggestion pointing at
    /// the closest real field. Pins serde's `unknown field` phrasing: a
    /// toml/serde bump that reshapes the message fails this loudly.
    #[test]
    fn unknown_field_with_close_typo_suggests_the_real_field() {
        let err =
            parse_config("[server]\nprt = 8080\n").expect_err("an unknown field must be rejected");

        assert!(
            err.contains("unknown field `prt`"),
            "expected serde's unknown-field phrasing, got: {err}"
        );
        assert!(
            err.contains("did you mean `port`?"),
            "expected a `port` suggestion, got: {err}"
        );
    }

    /// A bad provider `format` is an unknown enum variant (`format` is the
    /// `Format` enum); the enhancer handles the `unknown variant` shape too.
    #[test]
    fn unknown_provider_format_variant_suggests_the_real_format() {
        let raw = "\
[providers.p]
format = \"openai-chatt\"
base_url = \"http://127.0.0.1:1\"
credential = \"env://K\"
auth = \"bearer\"
";
        let err = parse_config(raw).expect_err("a bad provider format must be rejected");

        assert!(
            err.contains("unknown variant `openai-chatt`"),
            "expected serde's unknown-variant phrasing, got: {err}"
        );
        assert!(
            err.contains("did you mean `openai-chat`?"),
            "expected an `openai-chat` suggestion, got: {err}"
        );
    }

    /// A typo'd `[retry.classes]` key is a bad `ConfigFailureClass` enum
    /// map key -- also surfaced by serde as an unknown variant.
    #[test]
    fn unknown_retry_class_key_variant_suggests_the_real_class() {
        let err = parse_config("[retry.classes]\nrate-limitedd = 1\n")
            .expect_err("a bad retry.classes key must be rejected");

        assert!(
            err.contains("unknown variant `rate-limitedd`"),
            "expected serde's unknown-variant phrasing, got: {err}"
        );
        assert!(
            err.contains("did you mean `rate-limited`?"),
            "expected a `rate-limited` suggestion, got: {err}"
        );
    }

    /// A token far from every known field yields NO suggestion -- the
    /// enhancer must not invent a guess for garbage. The original message
    /// is returned unchanged.
    #[test]
    fn low_confidence_token_gets_no_suggestion() {
        let err = parse_config("[server]\nqqqqqqqq = 1\n")
            .expect_err("an unknown field must still be rejected");

        assert!(
            err.contains("unknown field `qqqqqqqq`"),
            "expected serde's unknown-field phrasing, got: {err}"
        );
        assert!(
            !err.contains("did you mean"),
            "a low-confidence token must not get a suggestion, got: {err}"
        );
    }

    /// A parse error with no unknown-field/variant shape (plain syntax
    /// error) passes through untouched -- never a new error class, never a
    /// spurious suggestion.
    #[test]
    fn syntax_error_passes_through_without_suggestion() {
        let err = parse_config("this = = broken\n").expect_err("broken TOML must be rejected");

        assert!(
            !err.contains("did you mean"),
            "a plain syntax error must not gain a suggestion, got: {err}"
        );
    }

    /// A well-formed config still parses through the funnel.
    #[test]
    fn valid_config_parses() {
        let cfg = parse_config("[server]\nport = 8080\n").expect("a valid config must parse");
        assert_eq!(cfg.server.port, 8080);
    }

    /// The offending value text itself contains "expected ", which toml
    /// echoes into the source-line preview BEFORE serde's candidate list.
    /// The enhancer must anchor its scan to the "unknown field" marker so the
    /// preview never becomes candidate material -- otherwise it would parse
    /// the offending token out of the preview and suggest it back verbatim.
    #[test]
    fn value_text_containing_expected_never_echoes_the_token_back() {
        let err = parse_config("[server]\nprt = \"as expected value\"\n")
            .expect_err("an unknown field must be rejected");

        assert!(
            err.contains("unknown field `prt`"),
            "expected serde's unknown-field phrasing, got: {err}"
        );
        assert!(
            !err.contains("did you mean `prt`?"),
            "the offending token must never be echoed back as a suggestion, got: {err}"
        );
    }
}
