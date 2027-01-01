//! The single production `Config` parse funnel plus a did-you-mean
//! enhancer for its "unknown field" / "unknown variant" errors.
//!
//! `toml` 1.x's error `Display` already carries the source line, a caret,
//! and serde's `unknown field `X`, expected one of `a`, `b`` candidate
//! list. The enhancer reads the offending token and the candidate list
//! back out of serde's own message, scores each candidate against the
//! token, and appends a `did you mean `Y`?` line for the closest match.
//! There is deliberately NO second field-name registry: the candidate
//! list is exactly the one serde already emitted, so it cannot drift from
//! the real struct fields.
//!
//! WHY parse the message text rather than a structured error: the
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
    let suggestion = closest_candidate(err.message());
    if refuses_a_key_like_a_name_list(err, text)
        && let Some(before) = display.trim_end().strip_suffix(err.message())
    {
        display = format!("{before}unknown field {WITHHELD_KEY}");
    }
    if let Some(line) = unknown_key_line(err, text).or_else(|| rejected_value_table_line(err)) {
        display = format!("{}\n{line}", display.trim_end());
    }
    if let Some(best) = suggestion {
        display.push_str(&format!("\n\ndid you mean `{best}`?"));
    }
    display
}

/// Whether `err` is serde's `unknown field `X`` with no list of accepted names,
/// as a flattened table gives it, for a key X of `text` that holds a backtick:
/// the message could read as one that has such a list. Any table of `text` that
/// holds X counts, because an error path does not always name one table: an
/// entry name can be empty or hold a dot.
fn refuses_a_key_like_a_name_list(err: &toml::de::Error, text: &str) -> bool {
    let key = err
        .message()
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.strip_suffix('`'))
        .filter(|key| key.contains('`'));
    key.is_some_and(|key| toml::from_str(text).is_ok_and(|root: toml::Table| holds_key(&root, key)))
}

/// Whether `table`, or a table at any depth in it, has the key `key`.
fn holds_key(table: &toml::Table, key: &str) -> bool {
    fn value_holds_key(value: &toml::Value, key: &str) -> bool {
        match value {
            toml::Value::Table(table) => holds_key(table, key),
            toml::Value::Array(items) => items.iter().any(|item| value_holds_key(item, key)),
            _ => false,
        }
    }
    table.contains_key(key) || table.values().any(|value| value_holds_key(value, key))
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

/// Read the offending token and the candidate list from serde's `message` and
/// return the closest candidate when it scores at/above the threshold.
fn closest_candidate(message: &str) -> Option<String> {
    let (token, expected) = refused_and_expected(message)?;
    let (best_score, best) = backtick_tokens(expected)
        .into_iter()
        .filter(|candidate| candidate != token)
        .map(|candidate| (strsim::jaro_winkler(token, &candidate), candidate))
        .max_by(|(a, _), (b, _)| a.total_cmp(b))?;
    (best_score >= SUGGESTION_THRESHOLD).then_some(best)
}

/// The refused name of serde's `unknown field `X`, expected ...` or `unknown
/// variant `X`, expected ...`, and the text after `expected `. `None` for any
/// other message and for one that lists no names.
///
/// The refused name is text of the config and can hold line breaks, backticks
/// and the word `expected`, so the list is taken from the last `expected` that
/// follows a backtick: serde writes the name first and the list last.
fn refused_and_expected(message: &str) -> Option<(&str, &str)> {
    ["unknown field `", "unknown variant `"]
        .into_iter()
        .find_map(|marker| message.strip_prefix(marker))?
        .rsplit_once("`, expected ")
}

/// Split the refused name off an `unknown field` / `unknown variant` message
/// and return only what follows `expected `: the names the config accepts there
/// and any line [`parse_config`] added. `None` for any other message.
#[must_use]
pub fn split_unknown_name(message: &str) -> Option<&str> {
    refused_and_expected(message).map(|(_refused, after)| after)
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
    /// echoes into the source-line preview. The enhancer reads serde's message
    /// without the preview, so the preview never becomes candidate material.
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

    /// Error text inside a refused value, or beside it on the same source
    /// line, is no source of names: the suggestion is always one of the names
    /// serde lists for this error.
    #[test]
    fn the_suggestion_is_always_a_name_serde_expected() {
        let rows = [
            (
                "source line of an unknown key",
                "[server]\nprt = \"unknown field `FAKE-a`, expected `FAKE-b`\"\n",
                Some("port"),
            ),
            (
                "refused value on one line",
                "[providers.p]\nformat = \"FAKE-a`, expected `FAKE-b`\"\n",
                None,
            ),
            (
                "refused value of several lines",
                "[providers.p]\nformat = \"FAKE-a`, expected `FAKE-b`\\nFAKE-c\"\n",
                None,
            ),
        ];
        for (row, text, expected) in rows {
            let err = parse_config(text).expect_err("the config must be refused");

            let suggestion = err
                .lines()
                .last()
                .and_then(|line| line.strip_prefix("did you mean `"))
                .and_then(|rest| rest.strip_suffix("`?"));
            assert_eq!(suggestion, expected, "row `{row}`: {err}");
        }
    }

    /// A provider entry refuses an unknown key without a list of accepted
    /// names. The error of a key that looks like such a list has none either,
    /// whatever the entry is called.
    #[test]
    fn a_key_that_looks_like_a_name_list_gives_no_names() {
        const SIBLING: &str = "[providers.a]\nformat = \"openai-chat\"\n\
                               base_url = \"http://127.0.0.1:1\"\ncredential = \"env://K\"\n\
                               auth = \"bearer\"\nheader_extras = { h = \"v\" }\n";
        let error = |entry: &str, key: &str| {
            parse_config(&format!(
                "{SIBLING}[providers.{entry}]\nformat = \"openai-chat\"\n\
                 credential = \"env://K\"\nauth = \"bearer\"\n\"{key}\" = 1\n"
            ))
            .expect_err("an unknown key must be refused")
        };
        let ordinary = error("p", "max_atempts");
        assert!(
            ordinary.ends_with(
                "\nunknown field `max_atempts`\nunknown key `max_atempts` in `[providers.p]`"
            ),
            "{ordinary}"
        );

        let rows = [
            (
                "plain entry name",
                "p",
                "\nunknown key (name withheld) in `[providers.p]`",
            ),
            ("empty entry name", "\"\"", ""),
            ("name of another entry's table", "\"a.header_extras\"", ""),
        ];
        for (row, entry, key_line) in rows {
            for key in ["x`, expected `FAKE-b", "x`, expected `FAKE-b`\\nFAKE-c"] {
                let err = error(entry, key);
                assert!(
                    err.ends_with(&format!("\nunknown field (name withheld){key_line}")),
                    "row `{row}`: {err}"
                );
            }
        }
    }
}
