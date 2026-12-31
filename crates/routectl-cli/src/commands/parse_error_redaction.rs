//! Fail-safe redaction of `parse_config` (toml/serde) diagnostics down to
//! provably-secret-free content, shared by every command that surfaces a
//! config parse error to the terminal.
//!
//! The redaction is allowlist / fail-safe by construction: a line is retained
//! ONLY when its shape is recognized as value-free, and every backtick-quoted
//! name on a retained line is kept only when it passes a strict bare-key
//! allowlist; anything unrecognized is dropped. A blocklist would be wrong here
//! -- toml/serde echo the offending config VALUE in several places (the
//! numbered source-line preview, `invalid type:`/`invalid value:` clauses, the
//! backtick token of an `unknown variant` clause, and the backtick token of an
//! `unknown field`/`duplicate key` clause when the offending TOML key is a
//! quoted string). A mistyped secret in a non-string field or a secret used as
//! a quoted key would otherwise reach the terminal. Schema field/variant NAMES
//! (always bare keys) are safe to keep; field VALUES never are.
//!
//! The key an error is about is kept only when `is_showable_key` accepts it, on
//! the unknown-key line and in a type or value clause. Two other names are held
//! to the bare-key rule alone: an entry name in the table path of the
//! unknown-key line, and the name on the `did you mean` line. The table of a
//! rejected value holds no entry name; the router names only its fixed part.

use routectl_router::{
    QUOTED_NAME_PLACEHOLDER, REJECTED_VALUE_TABLE, WITHHELD_KEY, is_bare_key, is_rejected_value,
    is_showable_key,
};

/// The key of the source line a diagnostic points at.
enum LineKey {
    Shown(String),
    Withheld,
}

/// Redact a `parse_config` error down to provably-safe content. See the module
/// docs for why this is fail-safe (allowlist) rather than a blocklist.
pub(crate) fn redact_parse_error(err: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut key: Option<LineKey> = None;
    let table = err.lines().last().and_then(rejected_value_table);
    for line in err.lines() {
        if is_header_line(line) {
            out.push(line.to_string());
        } else if is_source_snippet_row(line) {
            // The snippet echoes the value and is always dropped, but its key
            // (text left of `=`), when showable, names the field in a
            // following type/value clause.
            key = snippet_key(line).or(key);
        } else if let Some(safe) = sanitize_clause(line, key.as_ref(), table) {
            out.push(safe);
        }
    }
    out.join("\n")
}

/// The path-free class message for a config file that could not be read.
///
/// Shared with the login auto-surface, which reaches the same condition on
/// its own (it reads `config.toml` directly rather than through the loader)
/// and must not echo the path either -- it embeds the operator's home
/// directory and login output gets pasted into bug reports.
pub(crate) const CONFIG_UNREADABLE: &str = "the config file could not be read";

/// Redact the read-only loader's error before it is surfaced to the terminal.
/// `load_effective_config_unvalidated` formats several failures with FULL
/// filesystem paths: a `parse_config` failure as `config parse error in
/// <path>: <toml diagnostic>` (whose diagnostic can also inline the offending
/// config VALUE) and an unreadable config as `cannot read config <path>: <io
/// error>`. The parse shape is cut at the `TOML parse error` header (dropping
/// the wrapping path) and run through the shared fail-safe
/// `redact_parse_error`; the path-bearing IO shape collapses to a path-free
/// class message. Any other loader error (version/legacy-key
/// rejection) carries no path or value and is kept verbatim so it stays
/// actionable.
pub fn redact_config_load_error(err: &str) -> String {
    if let Some(idx) = err.find("TOML parse error") {
        return redact_parse_error(&err[idx..]);
    }
    if err.starts_with("cannot read config") {
        return CONFIG_UNREADABLE.to_string();
    }
    err.to_string()
}

/// Whether `line` is the toml diagnostic header (`TOML parse error at line N,
/// column M`), which carries only line/column numbers.
fn is_header_line(line: &str) -> bool {
    line.trim_start().starts_with("TOML parse error")
}

/// Whether `key` is a bare key or a dotted path of bare keys. Any name that
/// is not is treated as user-controlled and unsafe to echo.
fn is_bare_dotted_key(key: &str) -> bool {
    key.split('.').all(is_bare_key)
}

/// Extract the key (text left of the first `=`) from a numbered snippet
/// source row, e.g. `3 | port = "..."` yields `port`; it is withheld when
/// `is_showable_key` refuses a dotted part. Returns `None` for rows with no
/// key: separator/caret rows and table headers. The value (right of `=`) is
/// never inspected.
fn snippet_key(row: &str) -> Option<LineKey> {
    let after_pipe = row.split_once('|')?.1;
    let key = after_pipe.split_once('=')?.0.trim();
    if key.starts_with('[') {
        return None;
    }
    Some(if key.split('.').all(is_showable_key) {
        LineKey::Shown(key.to_string())
    } else {
        LineKey::Withheld
    })
}

/// The table named by the router's line for a rejected value, only in that
/// line's exact form.
fn rejected_value_table(line: &str) -> Option<&str> {
    let table = line
        .strip_prefix(REJECTED_VALUE_TABLE)?
        .strip_prefix('`')?
        .strip_suffix('`')?;
    table.split('.').all(is_showable_key).then_some(table)
}

/// The one wording for a value whose type or shape its field does not accept.
fn rejected_value_message(key: Option<&LineKey>, table: Option<&str>) -> String {
    if let Some(LineKey::Shown(name)) = key {
        return format!("value rejected for field `{name}` (type/value mismatch)");
    }
    let place = table.map_or_else(String::new, |table| format!(" in table `{table}`"));
    let reason = if key.is_some() {
        "; the key is not shown, in case it is a secret"
    } else {
        ""
    };
    format!("value rejected (type/value mismatch){place}{reason}")
}

/// Render a recognized-safe clause line, or `None` to drop an unrecognized
/// shape. `invalid type:`/`invalid value:` clauses embed the raw value, so they
/// and the other clauses of [`is_rejected_value`] collapse to
/// [`rejected_value_message`]. For `unknown field`/`unknown variant` the
/// FIRST backtick token is the USER-controlled name/value the config carried
/// (a `literal:` credential, or even a bare-key-shaped secret) -- it is always
/// dropped, and only the schema candidate list after `expected` survives.
/// An unknown KEY is named by the router's own `unknown key` line instead,
/// kept only in its exact form.
/// `duplicate key` collapses to a class message (its token is user-controlled
/// with no safe remainder). `missing field` names a SCHEMA field the config
/// omitted, so its token is kept when it is a bare key.
fn sanitize_clause(line: &str, key: Option<&LineKey>, table: Option<&str>) -> Option<String> {
    let clause = line.trim();
    if clause.contains("invalid type:")
        || clause.contains("invalid value:")
        || is_rejected_value(clause)
    {
        return Some(rejected_value_message(key, table));
    }
    if clause.starts_with("unknown variant ") {
        return Some(drop_offending_keep_candidates(
            clause,
            "unknown variant rejected",
        ));
    }
    if clause.starts_with("unknown field ") {
        return Some(drop_offending_keep_candidates(
            clause,
            "unknown field rejected",
        ));
    }
    if clause.starts_with("unknown key ") {
        return is_shown_unknown_key(clause).then(|| clause.to_string());
    }
    if clause.starts_with("duplicate key ") {
        return Some("duplicate key rejected".to_string());
    }
    if clause.starts_with("missing field ") {
        return Some(keep_schema_token(clause, "missing field"));
    }
    if clause.starts_with("did you mean ") {
        return Some(sanitize_backtick_names(clause));
    }
    None
}

/// Whether `clause` is exactly the router's line naming an unknown key and
/// its table: the key showable or withheld, each table name a bare key or
/// the quoted-name placeholder.
fn is_shown_unknown_key(clause: &str) -> bool {
    let Some(rest) = clause.strip_prefix("unknown key ") else {
        return false;
    };
    let place = rest.strip_prefix(WITHHELD_KEY).or_else(|| {
        let (key, place) = rest.strip_prefix('`')?.split_once('`')?;
        is_showable_key(key).then_some(place)
    });
    let is_shown_table = |path: &str| {
        path.split('.')
            .all(|segment| is_bare_key(segment) || segment == QUOTED_NAME_PLACEHOLDER)
    };
    place.is_some_and(|place| {
        place == " at the top level"
            || place
                .strip_prefix(" in `[")
                .and_then(|rest| rest.strip_suffix("]`"))
                .is_some_and(is_shown_table)
    })
}

/// Drop the FIRST (user-controlled) backtick token of a clause and keep only
/// the schema candidate list after `expected`. serde renders the offending
/// field/variant the config carried in that first token -- which can be a
/// `literal:` credential or a bare-key-shaped secret -- so it is dropped
/// unconditionally, never allowlisted. The value token is consumed by matching
/// its two backticks BEFORE searching for `expected`, so a token that itself
/// contains the word `expected` cannot slice the candidate list. Collapses to
/// `class` alone when the grammar does not match.
fn drop_offending_keep_candidates(clause: &str, class: &str) -> String {
    let after_token = clause
        .split_once('`')
        .and_then(|(_, r)| r.split_once('`'))
        .map(|(_, tail)| tail);
    match after_token.and_then(|t| t.split_once("expected")) {
        Some((_, candidates)) => {
            format!("{class}, expected{}", sanitize_backtick_names(candidates))
        }
        None => class.to_string(),
    }
}

/// Keep the single backtick token of a `missing field `X`` clause when it is a
/// bare key. Unlike unknown-field, `X` here is the SCHEMA field the config
/// omitted (not user input), so naming it is safe. Collapses to `class` when
/// the token is absent or non-bare.
fn keep_schema_token(clause: &str, class: &str) -> String {
    match clause
        .split_once('`')
        .and_then(|(_, r)| r.split_once('`'))
        .map(|(name, _)| name)
    {
        Some(name) if is_bare_dotted_key(name) => format!("{class} `{name}`"),
        _ => class.to_string(),
    }
}

/// Rebuild a schema candidate list keeping every backtick-quoted token ONLY
/// when it passes the bare-key allowlist, dropping the rest. Applied to the
/// `expected one of `a`, `b`` names (and the `did you mean` suggestion) -- all
/// schema-controlled, so bare-gating is a belt-and-suspenders strip rather than
/// the primary defense (the user-controlled offending token is dropped by the
/// caller before this ever runs). Text outside backticks is preserved verbatim.
fn sanitize_backtick_names(clause: &str) -> String {
    let mut out = String::with_capacity(clause.len());
    let mut rest = clause;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('`') else {
            // Unbalanced trailing backtick: drop the remainder to fail safe.
            return out;
        };
        let token = &after_open[..close];
        if is_bare_dotted_key(token) {
            out.push('`');
            out.push_str(token);
            out.push('`');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Whether `line` is a toml snippet row that echoes source bytes: the `|`
/// separator/caret rows (`  |`, `  | ^^^`) or a numbered source row
/// (`<n> | <verbatim source>`).
fn is_source_snippet_row(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with('|') {
        return true;
    }
    let digits_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    digits_end > 0 && trimmed[digits_end..].trim_start().starts_with('|')
}

#[cfg(test)]
mod tests {
    use super::redact_parse_error;

    #[test]
    fn redact_parse_error_keeps_header_and_drops_unknown_field_token() {
        let raw = "TOML parse error at line 6, column 1\n  |\n6 | api_key_ref = \"literal:top-secret\"\n  | ^^^^^^^^^^^\nunknown field `api_key_ref`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("top-secret"), "{redacted}");
        assert!(redacted.contains("line 6, column 1"), "{redacted}");
        assert!(redacted.contains("unknown field"), "{redacted}");
        // The offending field name is USER-controlled (a config key can be a
        // quoted secret), so it is dropped even when it is a bare key.
        assert!(!redacted.contains("api_key_ref"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_drops_a_bare_key_shaped_unknown_field_token() {
        // The offending key fits the bare-key alphabet yet is user-controlled
        // (a secret can be shaped `sk-live-ABC_123`), so it must NOT survive;
        // only the schema candidate names do.
        let raw = "unknown field `sk-live-ABC_123`, expected one of `kind`, `base_url`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("sk-live-ABC_123"), "{redacted}");
        assert!(!redacted.contains("ABC_123"), "{redacted}");
        assert!(redacted.contains("kind"), "{redacted}");
        assert!(redacted.contains("base_url"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_keeps_only_the_exact_unknown_key_line() {
        let kept = [
            "unknown key `max_atempts` in `[retry]`",
            "unknown key `max_atempts` at the top level",
            "unknown key (name withheld) in `[providers.<quoted name>.cloud]`",
        ];
        let dropped = [
            "unknown key `literal:sk-LEAKED` in `[retry]`",
            "unknown key `sk-live-ABC_123` in `[retry]`",
            "unknown key `max_atempts` in `[literal:sk-LEAKED]`",
            "unknown key `max_atempts` in `[retry]` = sk-LEAKED",
            "unknown key `max_atempts` sk-LEAKED",
        ];

        for line in kept {
            assert_eq!(redact_parse_error(line), line);
        }
        for line in dropped {
            assert_eq!(redact_parse_error(line), "", "{line}");
        }
    }

    #[test]
    fn redact_parse_error_keeps_missing_field_schema_token() {
        // `missing field` names a SCHEMA field the config omitted (not user
        // input), so the token is kept when it is a bare key.
        let raw = "missing field `base_url`";
        let redacted = redact_parse_error(raw);
        assert!(redacted.contains("base_url"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_drops_a_secret_shaped_quoted_key_from_unknown_field() {
        // A TOML key can be an arbitrary quoted string; serde renders it as the
        // (unquoted) backtick token of an `unknown field` clause. A `literal:`
        // credential used as a key must be dropped, while the safe schema
        // candidate names survive.
        let raw = "unknown field `literal:sk-live-LEAKED`, expected one of `server`, `providers`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("LEAKED"), "{redacted}");
        assert!(!redacted.contains("literal:"), "{redacted}");
        assert!(redacted.contains("server"), "{redacted}");
        assert!(redacted.contains("providers"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_drops_a_secret_shaped_duplicate_key() {
        let raw = "duplicate key `literal:sk-DUPE-LEAKED` in table `providers`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("LEAKED"), "{redacted}");
        assert!(!redacted.contains("literal:"), "{redacted}");
        // The duplicated key is user-controlled with no safe remainder, so the
        // whole clause collapses to a class-only message.
        assert_eq!(redacted, "duplicate key rejected", "{redacted}");
    }

    #[test]
    fn redact_parse_error_strips_value_from_type_mismatch_clause() {
        // serde embeds the raw offending value verbatim in a type-mismatch
        // clause; the numbered snippet row echoes it too. Both must be gone.
        let raw = "TOML parse error at line 5, column 8\n  |\n5 | port = \"sk-live-LEAKED\"\n  |        ^^^^^^^^^^^^^^^^\ninvalid type: string \"sk-live-LEAKED\", expected u16";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("sk-live-LEAKED"), "{redacted}");
        assert!(!redacted.contains("LEAKED"), "{redacted}");
        assert!(redacted.contains("line 5, column 8"), "{redacted}");
        // The field name recovered from the snippet key stays useful.
        assert!(redacted.contains("port"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_names_the_key_of_a_wrong_type_line_only_when_every_part_is_showable() {
        const WITHHELD: &str = "value rejected (type/value mismatch); the key is not shown, in case \
                                it is a secret";
        let named = [
            "port",
            "server.port",
            "cache_write_5m_per_mtok",
            "server-error",
            "retry.classes.server-error",
        ];
        let withheld = [
            "sk-live-FAKE42",
            "sk-fake-key",
            "skfake42",
            "SKFAKE",
            "server-errorx",
            "\"port\"",
            "sk-live-FAKE42.port",
            "models.my-model.context_window",
            "server..port",
        ];
        let redacted = |key: &str| {
            redact_parse_error(&format!(
                "TOML parse error at line 5, column 8\n  |\n5 | {key} = \"x\"\n  |        ^^^\n\
                 invalid type: string \"x\", expected u16"
            ))
        };

        for key in named {
            let line = format!("value rejected for field `{key}` (type/value mismatch)");
            assert_eq!(
                redacted(key),
                format!("TOML parse error at line 5, column 8\n{line}")
            );
        }
        for key in withheld {
            assert_eq!(
                redacted(key),
                format!("TOML parse error at line 5, column 8\n{WITHHELD}"),
                "`{key}`"
            );
        }
    }

    #[test]
    fn redact_parse_error_names_the_table_of_a_withheld_key() {
        let withheld = |place: &str| {
            format!(
                "\nvalue rejected (type/value mismatch){place}; the key is not shown, in case it \
                 is a secret"
            )
        };
        let mismatch = "invalid type: integer `5`, expected struct";
        let untagged = "data did not match any variant of untagged enum OtherValue";
        let rows = [
            (
                "type mismatch",
                "sk-FAKE1 = 5",
                mismatch,
                "models",
                withheld(" in table `models`"),
            ),
            (
                "untagged value, any table and enum",
                "sk-FAKE1 = 5",
                untagged,
                "retry.classes",
                withheld(" in table `retry.classes`"),
            ),
            (
                "untagged value, shown key",
                "heavy = 5",
                untagged,
                "aliases",
                "\nvalue rejected for field `heavy` (type/value mismatch)".to_string(),
            ),
            (
                "table that cannot be shown",
                "sk-FAKE1 = 5",
                mismatch,
                "models.sk-FAKE1",
                withheld(""),
            ),
            (
                "header row holds no key",
                "[models.sk-FAKE1] # a = b",
                mismatch,
                "models",
                "\nvalue rejected (type/value mismatch) in table `models`".to_string(),
            ),
            (
                "array element row holds no key",
                "  5, # sk-FAKE1",
                mismatch,
                "server.auth",
                "\nvalue rejected (type/value mismatch) in table `server.auth`".to_string(),
            ),
            (
                "row with no key, table that cannot be shown",
                "  5, # sk-FAKE1",
                mismatch,
                "models.sk-FAKE1",
                "\nvalue rejected (type/value mismatch)".to_string(),
            ),
            (
                "choice value, shown key",
                "format = 5 # sk-FAKE1",
                "wanted string or table",
                "providers",
                "\nvalue rejected for field `format` (type/value mismatch)".to_string(),
            ),
            (
                "choice value, withheld key",
                "sk-FAKE1.format = 5",
                "wanted string or table",
                "providers",
                withheld(" in table `providers`"),
            ),
            (
                "choice clause in another form",
                "sk-FAKE1.format = 5",
                "wanted string or table sk-FAKE1",
                "providers",
                String::new(),
            ),
            (
                "untagged clause in another form",
                "sk-FAKE1 = 5",
                "data did not match any variant of untagged enum OtherValue sk-FAKE1",
                "aliases",
                String::new(),
            ),
        ];

        for (row, source, clause, table, expected) in rows {
            let header = "TOML parse error at line 5, column 8";
            let raw = format!(
                "{header}\n  |\n5 | {source}\n  |        ^^^\n{clause}\n\
                 the rejected value is in table `{table}`"
            );

            assert_eq!(
                redact_parse_error(&raw),
                format!("{header}{expected}"),
                "{row}"
            );
        }
    }

    #[test]
    fn redact_parse_error_strips_value_from_unknown_variant_clause() {
        // A secret placed as an enum value lands in the backtick-quoted token
        // of an `unknown variant` clause -- that token must be dropped, the
        // schema candidate list kept.
        let raw = "TOML parse error at line 4, column 6\n  |\n4 | mode = \"sk-live-LEAKED\"\n  |        ^^^^^^^^^^^^^^^\nunknown variant `sk-live-LEAKED`, expected `fast` or `slow`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("LEAKED"), "{redacted}");
        assert!(redacted.contains("fast"), "{redacted}");
        assert!(redacted.contains("slow"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_unknown_variant_token_containing_expected_does_not_leak() {
        // The offending value can itself contain the word `expected`; the
        // redactor must consume the value token before reading the candidate
        // list rather than split on the first `expected`.
        let raw = "unknown variant `sk-expected-LEAKED`, expected `fast` or `slow`";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("LEAKED"), "{redacted}");
        assert!(!redacted.contains("sk-expected"), "{redacted}");
        assert!(redacted.contains("fast"), "{redacted}");
        assert!(redacted.contains("slow"), "{redacted}");
    }

    #[test]
    fn redact_parse_error_drops_unrecognized_line_shapes() {
        // A message shape the allowlist does not recognize is dropped wholesale
        // rather than echoed, even when it carries config bytes.
        let raw = "TOML parse error at line 2, column 1\n  |\n2 | secret = \"sk-live-LEAKED\"\n  | ^^^^^^\nsome unforeseen serde diagnostic mentioning sk-live-LEAKED inline";
        let redacted = redact_parse_error(raw);
        assert!(!redacted.contains("sk-live-LEAKED"), "{redacted}");
        assert!(!redacted.contains("unforeseen"), "{redacted}");
        assert_eq!(
            redacted, "TOML parse error at line 2, column 1",
            "{redacted}"
        );
    }
}
