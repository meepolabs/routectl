//! Fail-safe redaction of `parse_config` (toml/serde) diagnostics down to
//! provably-secret-free content, shared by every command that surfaces a
//! config parse error to the terminal.
//!
//! The redaction is an allowlist. An error is read by position: the header
//! `TOML parse error at line N, column M`, the three rows of the source
//! snippet, the clause, and the lines the router adds after it. A part is kept
//! only in its exact form and in its place; config values are never kept, and
//! the snippet is always dropped. Names of schema fields and variants are kept.
//!
//! An error of any other layout prints as its header, when it has one, and
//! `CONFIG_NOT_PARSED`. An error that has no header but starts with a
//! recognized clause prints that clause in its redacted form. An error of the
//! known layout whose clause is not recognized, such as a syntax error, prints
//! its header alone.
//!
//! The key an error is about is kept only when `is_showable_key` accepts it, on
//! the unknown-key line and in a type or value clause. An entry name in the
//! table path of the unknown-key line is held to the bare-key rule alone. The
//! name on the `did you mean` line is kept only when it is one of the names in
//! the `expected` list of the same error. The table of a rejected value holds
//! no entry name; the router names only its fixed part.

use routectl_router::{
    QUOTED_NAME_PLACEHOLDER, REJECTED_VALUE_TABLE, WITHHELD_KEY, is_bare_key, is_rejected_value,
    is_showable_key, split_unknown_name,
};

/// Starts the loader's line for a config that does not parse; the path, a
/// backtick, `: ` and the diagnostic follow.
const LOADER_PARSE_PREFIX: &str = "config parse error in `";

/// The key of the source line a diagnostic points at.
enum LineKey {
    Shown(String),
    Withheld,
}

/// Shown for a parse error whose layout is not the one the module docs name.
const CONFIG_NOT_PARSED: &str = "the config file could not be parsed";

/// Redact a `parse_config` error, or the error of a `toml_edit` parse, which
/// has the same layout, down to provably-safe content. See the module docs for
/// why this is fail-safe (allowlist) rather than a blocklist.
pub(crate) fn redact_parse_error(err: &str) -> String {
    let (header, rest) = err.split_once('\n').unwrap_or((err, ""));
    let Some((line, column)) = header_position(header) else {
        return sanitize_message(err, None).unwrap_or_else(|| CONFIG_NOT_PARSED.to_string());
    };
    let Some((source, message)) = split_snippet(rest, line) else {
        return format!("{header}\n{CONFIG_NOT_PARSED}");
    };
    match sanitize_message(message, snippet_key(source, column)) {
        Some(shown) => format!("{header}\n{shown}"),
        None => header.to_string(),
    }
}

/// The source text of the snippet `text` starts with, and the message after
/// it. `None` unless the snippet is exactly the bar row, the row of source line
/// `line` and the caret row.
fn split_snippet<'e>(text: &'e str, line: &str) -> Option<(&'e str, &'e str)> {
    let (bar, rest) = text.split_once('\n')?;
    let (source, rest) = rest.split_once('\n')?;
    let (carets, message) = rest.split_once('\n')?;
    let marks = carets.trim_start().strip_prefix('|')?.trim_start();
    let source = source.strip_prefix(line)?.strip_prefix(" | ")?;
    let is_snippet =
        bar.trim_start() == "|" && !marks.is_empty() && marks.bytes().all(|b| b == b'^');
    is_snippet.then_some((source, message))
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
/// error>`. The parse shape loses its wrapping path and runs through the
/// shared fail-safe `redact_parse_error`; the path-bearing IO shape collapses
/// to a path-free class message. Any other loader error
/// (version/legacy-key rejection) carries no path or value and is kept
/// verbatim so it stays actionable.
pub fn redact_config_load_error(err: &str) -> String {
    if let Some(rest) = err.strip_prefix(LOADER_PARSE_PREFIX) {
        let diagnostic = rest.split_once("`: ").map_or("", |(_path, after)| after);
        return redact_parse_error(diagnostic);
    }
    if err.starts_with(HEADER_START) {
        return redact_parse_error(err);
    }
    if err.starts_with("cannot read config") {
        return CONFIG_UNREADABLE.to_string();
    }
    err.to_string()
}

/// Starts the toml diagnostic header.
const HEADER_START: &str = "TOML parse error at line ";

/// The line and column of `line` when it is exactly the toml diagnostic header
/// (`TOML parse error at line N, column M`).
fn header_position(line: &str) -> Option<(&str, usize)> {
    let (row, column) = line.strip_prefix(HEADER_START)?.split_once(", column ")?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !is_number(row) || !is_number(column) {
        return None;
    }
    Some((row, column.parse().ok()?))
}

/// Whether `key` is a bare key or a dotted path of bare keys. Any name that
/// is not is treated as user-controlled and unsafe to echo.
fn is_bare_dotted_key(key: &str) -> bool {
    key.split('.').all(is_bare_key)
}

/// Extract the key (text left of the first `=`) from a snippet's source text,
/// e.g. `port = "..."` yields `port`; it is withheld when `is_showable_key`
/// refuses a dotted part. A row on which a multi-line string ends before
/// `column` can hold that string's text left of the `=`, so its key is withheld
/// too. Returns `None` for a row with no key, a table header included.
fn snippet_key(source: &str, column: usize) -> Option<LineKey> {
    let (key, _) = source.split_once('=')?;
    let key = key.trim();
    if key.starts_with('[') {
        return None;
    }
    let before: String = source.chars().take(column.saturating_sub(1)).collect();
    let ends_a_string = before.contains("\"\"\"") || before.contains("'''");
    Some(if !ends_a_string && key.split('.').all(is_showable_key) {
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

/// Render the message of an error, or `None` for an unrecognized one. A clause
/// of [`is_rejected_value`] can embed the raw value and collapses to
/// [`rejected_value_message`]. `duplicate key` collapses to a class message
/// (its token is user-controlled with no safe remainder). `missing field`
/// names a SCHEMA field the config omitted, so its token is kept when it is a
/// bare key.
fn sanitize_message(message: &str, key: Option<LineKey>) -> Option<String> {
    for class in ["unknown variant", "unknown field"] {
        if message
            .strip_prefix(class)
            .is_some_and(|rest| rest.starts_with(' '))
        {
            return Some(unknown_name_lines(message, class));
        }
    }
    let (clause, rest) = message.split_once('\n').unwrap_or((message, ""));
    if is_rejected_value(clause) {
        return Some(rejected_value_message(
            key.as_ref(),
            rejected_value_table(rest),
        ));
    }
    if clause.starts_with("duplicate key ") {
        return Some("duplicate key rejected".to_string());
    }
    if clause.starts_with("missing field ") {
        return Some(keep_schema_token(clause, "missing field"));
    }
    None
}

/// Render an `unknown field`/`unknown variant` message and the router's lines
/// after it. The refused name is the USER-controlled name/value the config
/// carried (a `literal:` credential, or even a bare-key-shaped secret), on one
/// line or several: it is always dropped, and only the schema candidate list
/// after `expected` survives. An unknown KEY is named by the router's own
/// `unknown key` line instead, kept only in its exact form, and a suggestion
/// only when it is one of the candidates. A message that lists no names, as for
/// a key of a provider entry, keeps the class and the router's line, which is
/// the last one; an error without that line ends with a line break.
fn unknown_name_lines(message: &str, class: &str) -> String {
    let rejected = format!("{class} rejected");
    let Some(tail) = split_unknown_name(message) else {
        return match message.rsplit_once('\n') {
            Some((_, line)) if is_shown_unknown_key(line) => format!("{rejected}\n{line}"),
            _ => rejected,
        };
    };
    let (names, router_lines) = tail.split_once('\n').unwrap_or((tail, ""));
    if !is_name_list(names) {
        return rejected;
    }
    let is_suggestion = |line: &str| {
        line.strip_prefix("did you mean ")
            .and_then(|rest| rest.strip_suffix('?'))
            .is_some_and(|name| is_quoted_name(name) && names.contains(name))
    };
    let mut out = format!("{rejected}, expected {names}");
    for line in router_lines.lines() {
        if is_shown_unknown_key(line) || is_suggestion(line) {
            out.push('\n');
            out.push_str(line);
        }
    }
    out
}

/// Whether `text` is a candidate list as serde writes one: `` `a` ``,
/// `` `a` or `b` `` or `` one of `a`, `b`, `c` ``, every name a bare key.
fn is_name_list(text: &str) -> bool {
    match text.strip_prefix("one of ") {
        Some(names) => names.split(", ").all(is_quoted_name),
        None => text.split(" or ").all(is_quoted_name),
    }
}

fn is_quoted_name(text: &str) -> bool {
    text.strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .is_some_and(is_bare_key)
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

#[cfg(test)]
mod tests {
    use super::{CONFIG_NOT_PARSED, redact_config_load_error, redact_parse_error};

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

        let redacted =
            |line: &str| redact_parse_error(&format!("unknown field `x`, expected `y`\n{line}"));
        let shown = "unknown field rejected, expected `y`";
        for line in kept {
            assert_eq!(redacted(line), format!("{shown}\n{line}"));
        }
        for line in dropped {
            assert_eq!(redacted(line), shown, "{line}");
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

    /// The rest of a diagnostic about source line `port = 5` at line 2.
    const REST: &str = "  |\n2 | port = 5\n  |        ^\ninvalid type: integer `5`, expected x";
    const SHOWN: &str = "value rejected for field `port` (type/value mismatch)";

    /// A complete error, and lines of the shapes the redactor keeps, or nearly.
    const PASTED: &str = "TOML parse error at line 1, column 1\n\
        \x20 |\n\
        1 | port = 5\n\
        \x20 | ^^^^\n\
        unknown field `prt`, expected `sk-FAKE1`\n\
        unknown key `port` in `[sk-FAKE2]`\n\
        did you mean `sk-FAKE1`?\n\
        did you mean `port`?\n\
        missing field `sk-FAKE3`\n\
        duplicate key `sk-FAKE4`\n\
        invalid type: sk-FAKE5\n\
        unknown variant `a`, expected `sk-FAKE6`\n\
        the rejected value is in table `models`";

    fn parse_error(text: &str) -> String {
        routectl_router::parse_config(text).expect_err("the config must be refused")
    }

    #[test]
    fn redact_parse_error_shows_nothing_of_a_refused_text_of_several_lines() {
        let escaped = PASTED.replace('\n', "\\n");
        let crlf = PASTED.replace('\n', "\r\n");
        let value = |text: &str| format!("[providers.p]\nformat = {text}\n");
        let key = |text: &str| format!("[server]\n\"{text}\" = 5\n");
        let entry_key = |text: &str| {
            format!(
                "[providers.p]\nformat = \"openai-chat\"\ncredential = \"env://K\"\n\
                 auth = \"bearer\"\n\"{text}\" = 5\n"
            )
        };
        let of_value = redact_parse_error(&parse_error(&value("\"QQQQ\"")));
        let of_key = redact_parse_error(&parse_error(&key("QQQQ")));
        let of_entry_key = redact_parse_error(&parse_error(&entry_key("QQQQ")));
        assert!(
            of_entry_key.ends_with(
                "\nunknown field rejected\nunknown key (name withheld) in `[providers.p]`"
            )
        );
        assert!(of_value.contains("rejected, expected one of `anthropic-messages`"));
        assert!(of_key.ends_with("unknown key (name withheld) in `[server]`"));
        let rows = [
            (
                "basic, escaped",
                value(&format!("\"QQQQ\\n{escaped}\"")),
                &of_value,
            ),
            (
                "basic, LF",
                value(&format!("\"\"\"QQQQ\n{PASTED}\"\"\"")),
                &of_value,
            ),
            (
                "basic, CRLF",
                value(&format!("\"\"\"QQQQ\r\n{crlf}\"\"\"")),
                &of_value,
            ),
            (
                "literal, LF",
                value(&format!("'''QQQQ\n{PASTED}'''")),
                &of_value,
            ),
            (
                "literal, CRLF",
                value(&format!("'''QQQQ\r\n{crlf}'''")),
                &of_value,
            ),
            (
                "non-ASCII",
                value(&format!("\"\"\"QQ\u{e9}\u{65e5}\n{PASTED}\n\u{65e5}\"\"\"")),
                &of_value,
            ),
            ("key", key(&format!("QQQQ\\n{escaped}")), &of_key),
            ("key, CRLF", key(&format!("QQQQ\\r\\n{escaped}")), &of_key),
            (
                "key of an entry, no backtick",
                entry_key("QQQQ\\nTOML parse error at line 1, column 1\\nsk-FAKE1"),
                &of_entry_key,
            ),
            (
                "key of an entry",
                entry_key(&format!("QQQQ\\n{escaped}")),
                &of_entry_key,
            ),
            (
                "key of an entry, one line",
                entry_key("x`, expected `sk-FAKE1"),
                &of_entry_key,
            ),
            (
                "key of an entry, router line",
                entry_key("sk-FAKE1\\nunknown key `port` in `[sk-FAKE2]"),
                &of_entry_key,
            ),
        ];
        for (row, config, expected) in rows {
            let raw = parse_error(&config);
            assert!(
                raw.contains("sk-FAKE1") || raw.contains("\nunknown field (name withheld)\n"),
                "premise, row `{row}`: {raw}"
            );

            assert_eq!(&redact_parse_error(&raw), expected, "row `{row}`");
        }
    }

    #[test]
    fn redact_parse_error_names_no_text_of_a_string_as_the_key() {
        const WITHHELD: &str = "value rejected (type/value mismatch) in table `server.auth`; the \
                                key is not shown, in case it is a secret";
        let rows = [
            (
                "array over several lines",
                "[server.auth]\ntokens = [\n  \"skfake = 1\",\n  5,\n]\n",
                "line 4, column 3",
                "value rejected (type/value mismatch) in table `server.auth`",
            ),
            (
                "row that ends a basic string",
                "[server.auth]\ntokens = [\"\"\"x\nskfake = 1\"\"\", 5]\n",
                "line 3, column 16",
                WITHHELD,
            ),
            (
                "row that ends a literal string",
                "[server.auth]\r\ntokens = ['''x\r\nskfake = 1''', 5]\r\n",
                "line 3, column 16",
                WITHHELD,
            ),
            (
                "row that ends a string of non-ASCII text",
                "[server.auth]\ntokens = [\"\"\"x\nskfake = \u{e9}\u{e9}\u{e9}\u{e9}\"\"\", 5]\n",
                "line 3, column 19",
                WITHHELD,
            ),
            (
                "non-ASCII text before the value",
                "[server.auth]\ntokens = [\"\u{e9}\u{65e5}\", 5]\n",
                "line 2, column 17",
                "value rejected for field `tokens` (type/value mismatch)",
            ),
            (
                "row that holds a whole triple-quoted string",
                "aliases = { a = \"\"\"v\"\"\", b = 5 }\n",
                "line 1, column 30",
                "value rejected (type/value mismatch) in table `aliases`; the key is not shown, \
                 in case it is a secret",
            ),
        ];
        for (row, config, position, expected) in rows {
            assert_eq!(
                redact_parse_error(&parse_error(config)),
                format!("TOML parse error at {position}\n{expected}"),
                "row `{row}`"
            );
        }
    }

    #[test]
    fn redact_parse_error_of_another_layout_shows_the_position_and_one_sentence() {
        let header = "TOML parse error at line 2, column 8";
        let position_only = format!("{header}\n{CONFIG_NOT_PARSED}");
        let rows = [
            (
                "known layout",
                format!("{header}\n{REST}"),
                format!("{header}\n{SHOWN}"),
            ),
            ("header alone", header.to_string(), position_only.clone()),
            (
                "file row before the snippet",
                format!("{header}\n --> skfake.toml:2:8\n{REST}"),
                position_only.clone(),
            ),
            (
                "two source rows",
                format!("{header}\n  |\n1 | skfake = 1\n{}", &REST[4..]),
                position_only.clone(),
            ),
            (
                "row of another line",
                format!("{header}\n{}", REST.replace("2 |", "3 |")),
                position_only.clone(),
            ),
            (
                "other marks",
                format!("{header}\n{}", REST.replace('^', "~")),
                position_only,
            ),
            (
                "text after the header",
                format!("{header} skfake\n{REST}"),
                CONFIG_NOT_PARSED.to_string(),
            ),
            (
                "indented header",
                format!(" {header}\n{REST}"),
                CONFIG_NOT_PARSED.to_string(),
            ),
            (
                "header with no numbers",
                format!("TOML parse error at line skfake, column \n{REST}"),
                CONFIG_NOT_PARSED.to_string(),
            ),
            (
                "header on a later line",
                format!("skfake\n{header}\n{REST}"),
                CONFIG_NOT_PARSED.to_string(),
            ),
            (
                "another header",
                "error[E1]: config.toml:2:8\nskfake\ndid you mean `port`?".to_string(),
                CONFIG_NOT_PARSED.to_string(),
            ),
            ("empty", String::new(), CONFIG_NOT_PARSED.to_string()),
        ];
        for (row, raw, expected) in rows {
            assert_eq!(redact_parse_error(&raw), expected, "row `{row}`");
        }
    }

    #[test]
    fn redact_parse_error_keeps_a_suggestion_only_from_the_expected_list() {
        let clause = "unknown field `prt`, expected one of `port`, `host`, `auth`";
        let shown = "unknown field rejected, expected one of `port`, `host`, `auth`";
        let kept = format!("{shown}\ndid you mean `port`?");
        let rows = [
            ("did you mean `port`?", kept.as_str()),
            ("did you mean `sk-FAKE1`?", shown),
            ("did you mean `port`? sk-FAKE1", shown),
            ("did you mean `port` or `sk-FAKE1`?", shown),
            ("did you mean `port`, `host`?", shown),
            ("did you mean port?", shown),
        ];
        for (line, expected) in rows {
            assert_eq!(
                redact_parse_error(&format!("{clause}\n\n{line}")),
                expected,
                "{line}"
            );
        }
    }

    #[test]
    fn redact_parse_error_keeps_only_a_name_list_in_the_form_serde_writes() {
        let rows = [
            ("`a`", "unknown field rejected, expected `a`"),
            ("`a` or `b`", "unknown field rejected, expected `a` or `b`"),
            (
                "one of `a`, `b`, `c`",
                "unknown field rejected, expected one of `a`, `b`, `c`",
            ),
            ("skfake `a`", "unknown field rejected"),
            ("one of `a`, skfake", "unknown field rejected"),
            ("one of `a`, `sk FAKE`", "unknown field rejected"),
        ];
        for (names, expected) in rows {
            let raw = format!("unknown field `x`, expected {names}");
            assert_eq!(redact_parse_error(&raw), expected, "{names}");
        }
    }

    #[test]
    fn redact_config_load_error_drops_the_path_and_reads_the_diagnostic() {
        let header = "TOML parse error at line 2, column 8";
        let shown = format!("{header}\n{SHOWN}");
        let finding = "config: alias `TOML parse error`: unknown model `m`";
        let rows = [
            (
                format!("config parse error in `/h/config.toml`: {header}\n{REST}"),
                shown.as_str(),
            ),
            (
                format!(
                    "config parse error in `/h/TOML parse error/config.toml`: {header}\n{REST}"
                ),
                shown.as_str(),
            ),
            (format!("{header}\n{REST}"), shown.as_str()),
            (
                "config parse error in `/h/config.toml`: config.toml:2:8 skfake".to_string(),
                CONFIG_NOT_PARSED,
            ),
            (
                format!("config parse error in `/h/config.toml`: skfake {header}\n{REST}"),
                CONFIG_NOT_PARSED,
            ),
            (finding.to_string(), finding),
        ];
        for (raw, expected) in rows {
            assert_eq!(redact_config_load_error(&raw), expected, "{raw}");
        }
    }
}
