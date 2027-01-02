//! `routectl whoami` -- print the OAuth provider state from the
//! routectl-managed credentials store. Exits 0 if at least one
//! seat is logged in; exits 2 otherwise (so shell scripts can
//! `if routectl whoami; then ...`).
//!
//! Seats are grouped under their provider: the default (unlabeled) seat
//! renders as `<provider> (default)` and each labeled seat as
//! `<provider>#<label>`, each with its own expiry. A lone default seat
//! still reads cleanly as a single block.

use std::collections::BTreeMap;
use std::path::Path;

use routectl_auth::OAuthStore;
use routectl_auth::oauth::types::{TokenRecord, unix_now};
use routectl_core::{Error, Result, render_operator_text};

use crate::commands::rerun::{
    SeatSurface, chosen_config_path, no_exact_login_sentence, seat_login_command, seat_login_hint,
};

/// `config_path` is the file the global `--config` flag or `ROUTECTL_CONFIG`
/// named, `None` when neither was given. whoami never reads it; an expired
/// seat's login hint names it, because that login offers its config change
/// to the same file.
pub async fn run(config_path: Option<&Path>) -> Result<i32> {
    let store = OAuthStore::open_default()
        .await
        .map_err(|e| Error::Auth(e.to_string()))?;
    let entries = store.list().await;

    if entries.is_empty() {
        println!("No oauth providers logged in.");
        println!("Run `routectl login <provider>` to authenticate.");
        return Ok(2);
    }

    let now = unix_now();
    let login_config = config_path.and_then(chosen_config_path);
    for line in render_whoami(&entries, now, login_config) {
        println!("{line}");
    }
    Ok(0)
}

/// One stored seat as seen by the renderer: the provider it belongs to,
/// an optional label (`None` for the default/unlabeled seat), and the
/// heading shown to the operator.
struct SeatView<'a> {
    provider: &'a str,
    label: Option<&'a str>,
    heading: String,
    rec: &'a TokenRecord,
}

/// Split a credentials-map seat key back into `(provider, label)`. The
/// unlabeled/default seat is the bare provider key (`label: None`); a
/// labeled seat keys as `provider#label`. Inverse of `seat_key`.
fn split_seat_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('#') {
        Some((provider, label)) => (provider, Some(label)),
        None => (key, None),
    }
}

/// Build the operator-facing lines for `routectl whoami`, grouping
/// seats under their provider. Pure so the grouping and per-seat
/// rendering are unit-testable without opening a store. A blank line
/// separates seats; the default seat is labeled `<provider> (default)`
/// and labeled seats as `<provider>#<label>`, each name rendered through
/// [`render_operator_text`].
fn render_whoami(
    entries: &[(String, TokenRecord)],
    now: u64,
    login_config: Option<&Path>,
) -> Vec<String> {
    // Group seats by provider so a pool reads as a block. The store
    // already returns keys in sorted order (BTreeMap), so collecting into
    // a BTreeMap of provider -> seats keeps both providers and their
    // seats sorted; the default seat sorts before any `provider#label`
    // because the bare key has no `#`.
    let mut by_provider: BTreeMap<&str, Vec<SeatView<'_>>> = BTreeMap::new();
    for (key, rec) in entries {
        let (provider, label) = split_seat_key(key);
        let shown_provider = render_operator_text(provider);
        let heading = match label {
            None => format!("{shown_provider} (default)"),
            Some(label) => format!("{shown_provider}#{}", render_operator_text(label)),
        };
        by_provider.entry(provider).or_default().push(SeatView {
            provider,
            label,
            heading,
            rec,
        });
    }

    let mut lines = Vec::new();
    let mut first = true;
    for seats in by_provider.into_values() {
        for seat in seats {
            if !first {
                lines.push(String::new());
            }
            first = false;
            lines.extend(render_seat(&seat, now, login_config));
        }
    }
    lines
}

/// Render the block of lines for a single seat.
fn render_seat(seat: &SeatView<'_>, now: u64, login_config: Option<&Path>) -> Vec<String> {
    let rec = seat.rec;
    let mut lines = vec![format!("seat: {}", seat.heading)];
    if let Some(email) = &rec.account.email {
        lines.push(format!("  email:       {email}"));
    }
    if let Some(account_id) = &rec.account.account_id {
        lines.push(format!("  account_id:  {account_id}"));
    }
    if !rec.scopes.is_empty() {
        lines.push(format!("  scopes:      {}", rec.scopes.join(", ")));
    }
    lines.push(format!(
        "  expires_in:  {}",
        format_expires_in(seat, now, login_config)
    ));
    lines.push(format!(
        "  obtained:    {}",
        format_unix(rec.obtained_at_unix)
    ));
    lines
}

fn format_expires_in(seat: &SeatView<'_>, now: u64, login_config: Option<&Path>) -> String {
    let expiry = seat.rec.expiry();
    let is_known = seat.rec.has_known_life();
    if !seat.rec.is_locally_usable(now) {
        let hint = seat_login_hint(
            seat_login_command(seat.provider, seat.label, login_config),
            "to refresh",
            no_exact_login_sentence(seat.provider, seat.label, login_config, SeatSurface::Listed),
        );
        let ago = format_duration(now.saturating_sub(expiry));
        return if is_known {
            format!("expired {ago} ago ({hint})")
        } else {
            format!("lifetime unknown; assumed expired {ago} ago and no longer used ({hint})")
        };
    }
    match expiry.saturating_sub(now) {
        0 => format!(
            "access token {}expired {} ago; refreshes on next use",
            if is_known { "" } else { "assumed " },
            format_duration(now - expiry)
        ),
        remaining if is_known => format_duration(remaining),
        remaining => format!("assumed {} (lifetime unknown)", format_duration(remaining)),
    }
}

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else if secs < 86_400 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
    }
}

fn format_unix(secs: u64) -> String {
    crate::local_time::calendar_text(
        secs as i64,
        time::UtcOffset::UTC,
        crate::local_time::TextLayout::SecondsUtc,
    )
    .unwrap_or_else(|| format!("unix {secs}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a `TokenRecord` for the renderer tests. `TokenRecord` is
    /// `#[non_exhaustive]`, so it cannot be struct-literal constructed
    /// from this crate; deserialize from JSON instead (the same on-disk
    /// shape `routectl login` persists).
    fn rec(email: &str, expires_at: u64) -> TokenRecord {
        rec_with_refresh(email, expires_at, "rtok")
    }

    fn rec_no_refresh(email: &str, expires_at: u64) -> TokenRecord {
        rec_with_refresh(email, expires_at, "")
    }

    fn rec_with_refresh(email: &str, expires_at: u64, refresh_token: &str) -> TokenRecord {
        let json = serde_json::json!({
            "access_token": "tok",
            "refresh_token": refresh_token,
            "token_type": "Bearer",
            "expires_at_unix": expires_at,
            "scopes": ["user:inference"],
            "account": { "email": email, "account_id": "acct-x" },
            "obtained_at_unix": 0,
        });
        serde_json::from_value(json).expect("valid TokenRecord json")
    }

    #[test]
    fn format_duration_buckets() {
        assert_eq!(format_duration(45), "45s");
        assert_eq!(format_duration(125), "2m 5s");
        assert_eq!(format_duration(3700), "1h 1m");
        assert_eq!(format_duration(90_000), "1d 1h");
    }

    fn expires_line(record: TokenRecord, now: u64) -> String {
        let seat = SeatView {
            provider: "anthropic",
            label: None,
            heading: String::new(),
            rec: &record,
        };
        format_expires_in(&seat, now, None)
    }

    #[test]
    fn an_unexpired_seat_shows_time_left() {
        let rows: &[(&str, TokenRecord)] = &[
            ("with refresh token", rec("a@example.com", 2000)),
            (
                "without refresh token",
                rec_no_refresh("a@example.com", 2000),
            ),
        ];
        for (row, record) in rows {
            assert_eq!(expires_line(record.clone(), 1500), "8m 20s", "row `{row}`");
        }
    }

    /// A token whose life is unknown is shown by the hour assumed for it, and
    /// as assumed.
    #[test]
    fn a_seat_with_an_unknown_token_life_shows_an_assumed_expiry() {
        const ISSUED: u64 = 100_000;
        let rows: &[(&str, u64, &str, &str)] = &[
            (
                "within the hour",
                ISSUED + 600,
                "rtok",
                "assumed 50m 0s (lifetime unknown)",
            ),
            (
                "past it, with a refresh token",
                ISSUED + 3660,
                "rtok",
                "access token assumed expired 1m 0s ago; refreshes on next use",
            ),
            (
                "past it, without one",
                ISSUED + 3660,
                "",
                "lifetime unknown; assumed expired 1m 0s ago and no longer used \
                 (run `routectl login anthropic` to refresh)",
            ),
        ];
        for (row, now, refresh_token, expected) in rows {
            for expires_at in [0, ISSUED] {
                let mut record = rec_with_refresh("a@example.com", expires_at, refresh_token);
                record.obtained_at_unix = ISSUED;
                assert_eq!(expires_line(record, *now), *expected, "row `{row}`");
            }
        }
    }

    /// A seat past expiry that holds a refresh token is usable, the same
    /// verdict doctor gives it: no login hint.
    #[test]
    fn an_expired_seat_with_a_refresh_token_refreshes_on_next_use() {
        let rows: &[(&str, u64, &str)] = &[
            (
                "past expiry",
                2000,
                "access token expired 8m 20s ago; refreshes on next use",
            ),
            (
                "at exact expiry",
                1500,
                "access token expired 0s ago; refreshes on next use",
            ),
        ];
        for (row, now, expected) in rows {
            let line = expires_line(rec("a@example.com", 1500), *now);
            assert_eq!(line, *expected, "row `{row}`");
            assert!(!line.contains("routectl login"), "row `{row}`: {line:?}");
        }
    }

    #[test]
    fn an_expired_seat_without_a_refresh_token_gets_the_login_hint() {
        let rows: &[(&str, u64, &str)] = &[
            (
                "past expiry",
                2000,
                "expired 8m 20s ago (run `routectl login anthropic` to refresh)",
            ),
            (
                "at exact expiry",
                1500,
                "expired 0s ago (run `routectl login anthropic` to refresh)",
            ),
        ];
        for (row, now, expected) in rows {
            let line = expires_line(rec_no_refresh("a@example.com", 1500), *now);
            assert_eq!(line, *expected, "row `{row}`");
        }
    }

    /// Through the full renderer, the two seats `doctor` tells apart by
    /// `is_locally_usable` read differently here too.
    #[test]
    fn render_whoami_tells_a_refreshable_seat_from_one_that_needs_login() {
        // Arrange
        let entries = vec![
            ("anthropic".to_string(), rec("a@example.com", 1_000)),
            (
                "anthropic#gone".to_string(),
                rec_no_refresh("b@example.com", 1_000),
            ),
        ];

        // Act
        let lines = render_whoami(&entries, 1_000 + 3_700, None);

        // Assert
        let expires: Vec<&String> = lines
            .iter()
            .filter(|line| line.starts_with("  expires_in:"))
            .collect();
        assert_eq!(
            expires,
            [
                "  expires_in:  access token expired 1h 1m ago; refreshes on next use",
                "  expires_in:  expired 1h 1m ago (run `routectl login anthropic --label gone` \
                 to refresh)",
            ],
        );
    }

    /// An expired seat's hint logs in that same seat: the labeled seat's
    /// command carries its `--label`, a label the shell would split is
    /// quoted, a non-default config file is named, and a label with no exact
    /// printable form gets no command at all, not even a partial one: the
    /// sentence names what has no exact form, the label before the path.
    ///
    /// Mutation check: drop `.option("--label", label)` from
    /// `seat_login_command` -> the labeled rows go red.
    #[test]
    fn an_expired_seat_names_the_login_for_that_seat() {
        use crate::commands::rerun::{
            NO_EXACT_COMMAND, NO_EXACT_CONFIG_PATH, NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR,
        };
        const UNPRINTABLE: &str = NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR;
        let rows: &[(&str, &str, Option<&str>, &str)] = &[
            (
                "default seat",
                "anthropic",
                None,
                "run `routectl login anthropic` to refresh",
            ),
            (
                "labeled seat",
                "anthropic#work",
                None,
                "run `routectl login anthropic --label work` to refresh",
            ),
            (
                "label the shell would split",
                "anthropic#bob's seat",
                None,
                "run `routectl login anthropic --label 'bob'\\''s seat'` to refresh",
            ),
            (
                "label with a control character",
                "anthropic#wo\u{1b}[2Jrk",
                None,
                UNPRINTABLE,
            ),
            (
                "config path with U+200B",
                "anthropic#work",
                Some("/srv/rc/my\u{200b}config.toml"),
                NO_EXACT_CONFIG_PATH,
            ),
            (
                "label and config path both with U+200B",
                "anthropic#wo\u{200b}rk",
                Some("/srv/rc/my\u{200b}config.toml"),
                UNPRINTABLE,
            ),
            (
                "label with a backtick",
                "anthropic#a`b",
                None,
                NO_EXACT_COMMAND,
            ),
            (
                "config path with a backtick",
                "anthropic#work",
                Some("/srv/rc/my`config.toml"),
                NO_EXACT_COMMAND,
            ),
            (
                "provider with U+200B, plain label",
                "anthro\u{200b}pic#work",
                None,
                NO_EXACT_COMMAND,
            ),
            (
                "provider with U+200B, no label",
                "anthro\u{200b}pic",
                None,
                NO_EXACT_COMMAND,
            ),
            (
                "provider and label with U+200B",
                "anthro\u{200b}pic#wo\u{200b}rk",
                None,
                NO_EXACT_COMMAND,
            ),
            (
                "non-default config file",
                "anthropic#work",
                Some("/srv/rc/my config.toml"),
                "run `routectl --config '/srv/rc/my config.toml' login anthropic --label work` \
                 to refresh",
            ),
        ];
        for (row, key, config, hint) in rows {
            // Arrange
            let entries = vec![((*key).to_string(), rec_no_refresh("a@example.com", 1_000))];

            // Act
            let lines = render_whoami(&entries, 1_000 + 3_700, config.map(Path::new));

            // Assert
            let expires = lines
                .iter()
                .find(|line| line.starts_with("  expires_in:"))
                .unwrap_or_else(|| panic!("row `{row}`: no expiry line in {lines:?}"));
            assert_eq!(
                *expires,
                format!("  expires_in:  expired 1h 1m ago ({hint})"),
                "row `{row}`"
            );
            if [UNPRINTABLE, NO_EXACT_CONFIG_PATH, NO_EXACT_COMMAND].contains(hint) {
                assert!(
                    !expires.contains('`') && !expires.contains("routectl login"),
                    "row `{row}`: a command was printed: {expires:?}"
                );
            }
        }
    }

    /// Rows recorded from the formatter this function used before.
    #[test]
    fn format_unix_renders_each_pinned_instant() {
        let rows: &[(&str, u64, &str)] = &[
            ("epoch", 0, "1970-01-01 00:00:00 UTC"),
            ("mid-year", 1_783_134_309, "2026-07-04 03:05:09 UTC"),
            ("pre-2038", 1_800_000_000, "2027-01-15 08:00:00 UTC"),
            (
                "last four-digit year",
                253_402_300_799,
                "9999-12-31 23:59:59 UTC",
            ),
            (
                "first five-digit year",
                253_402_300_800,
                "+10000-01-01 00:00:00 UTC",
            ),
            (
                "later five-digit year",
                300_000_000_000,
                "+11476-08-15 05:20:00 UTC",
            ),
            (
                "past the last year",
                1_000_000_000_000_000,
                "unix 1000000000000000",
            ),
            ("wraps negative", u64::MAX, "1969-12-31 23:59:59 UTC"),
            ("unrepresentable", 1u64 << 63, "unix 9223372036854775808"),
        ];
        for (name, secs, expected) in rows {
            assert_eq!(format_unix(*secs), *expected, "{name}");
        }
    }

    #[test]
    fn format_unix_uses_iso_like_format() {
        // Epoch second 0 = 1970-01-01 00:00:00 UTC.
        assert_eq!(format_unix(0), "1970-01-01 00:00:00 UTC");
    }

    #[test]
    fn split_seat_key_separates_default_and_labeled() {
        assert_eq!(split_seat_key("anthropic"), ("anthropic", None));
        assert_eq!(
            split_seat_key("anthropic#seat-b"),
            ("anthropic", Some("seat-b"))
        );
    }

    #[test]
    fn render_whoami_lists_seats_grouped_by_provider() {
        // Arrange: a provider with a default seat and a labeled seat.
        let entries = vec![
            ("anthropic".to_string(), rec("default@example.com", 4000)),
            (
                "anthropic#seat-b".to_string(),
                rec("seat-b@example.com", 4000),
            ),
        ];

        // Act
        let lines = render_whoami(&entries, 1000, None);

        // Assert: both seats render, the default labeled `(default)` and
        // the labeled seat as `anthropic#seat-b`, each with its own
        // expiry and email block.
        let joined = lines.join("\n");
        assert!(
            joined.contains("seat: anthropic (default)"),
            "default seat heading missing: {joined}"
        );
        assert!(
            joined.contains("seat: anthropic#seat-b"),
            "labeled seat heading missing: {joined}"
        );
        assert!(joined.contains("default@example.com"));
        assert!(joined.contains("seat-b@example.com"));
        // Two expiry lines -- one per seat.
        assert_eq!(
            joined.matches("expires_in:").count(),
            2,
            "each seat must show its own expiry: {joined}"
        );
    }

    /// The seat heading shows the provider and label through the terminal
    /// rule: escape sequences, bidirectional and zero-width characters are
    /// dropped, and an ordinary name prints as stored.
    #[test]
    fn seat_heading_renders_names_without_terminal_or_invisible_characters() {
        let rows: &[(&str, &str, &str)] = &[
            ("plain label", "anthropic#seat-b", "seat: anthropic#seat-b"),
            ("default seat", "anthropic", "seat: anthropic (default)"),
            (
                "ordinary non-ascii label",
                "anthropic#caf\u{e9}-\u{65e5}\u{672c}",
                "seat: anthropic#caf\u{e9}-\u{65e5}\u{672c}",
            ),
            (
                "label with escape, bidi override and zero width space",
                "anthropic#\u{1b}[31mwo\u{202e}rk\u{200b}-b",
                "seat: anthropic#work-b",
            ),
            (
                "provider with a bidi isolate",
                "anthro\u{2066}pic",
                "seat: anthropic (default)",
            ),
        ];
        for (row, key, heading) in rows {
            // Arrange
            let entries = vec![((*key).to_string(), rec("a@example.com", 4000))];

            // Act
            let lines = render_whoami(&entries, 1000, None);

            // Assert
            assert_eq!(lines[0], *heading, "row `{row}`");
        }
    }

    #[test]
    fn render_whoami_single_default_seat_reads_cleanly() {
        // A lone default seat renders one block with no `(default)`
        // ambiguity and no leading blank line.
        let entries = vec![("anthropic".to_string(), rec("solo@example.com", 4000))];
        let lines = render_whoami(&entries, 1000, None);
        assert_eq!(lines[0], "seat: anthropic (default)");
        assert!(!lines.is_empty());
        assert!(lines.join("\n").contains("solo@example.com"));
    }
}
