//! The literal `routectl` command a failure message tells the operator to
//! run again. It is printed only when it reproduces the failed invocation
//! exactly, against the same config file; otherwise the message says to
//! repeat the same command instead of printing a different one.

use std::borrow::Cow;
use std::path::Path;

use routectl_core::render_operator_text;

use super::seat::shell_word;

/// The variable the CLI's global `--config` flag also reads.
const CONFIG_ENV_VAR: &str = "ROUTECTL_CONFIG";
/// The file name under the config folder when no path is given.
const DEFAULT_CONFIG_FILE: &str = "config.toml";

/// `config_path` when a rerun must name it with `--config`; `None` when a
/// bare `routectl`, with neither `--config` nor `ROUTECTL_CONFIG`, resolves
/// the same file. That default path is never echoed: it embeds the
/// operator's home directory, and the operator did not write it.
pub fn chosen_config_path(config_path: &Path) -> Option<&Path> {
    let is_default = std::env::var_os(CONFIG_ENV_VAR).is_none()
        && routectl_core::config_dir::config_dir()
            .is_some_and(|dir| dir.join(DEFAULT_CONFIG_FILE) == config_path);
    (!is_default).then_some(config_path)
}

/// Whether `value` prints exactly as written: nothing is filtered out when it
/// is rendered for a terminal.
fn has_exact_form(value: &str) -> bool {
    matches!(render_operator_text(value), Cow::Borrowed(_))
}

/// A `routectl` command line built word by word. Each operator-written
/// value becomes one shell word holding exactly that value. A value with no
/// exact printable form (a control character, a path that is not UTF-8)
/// voids the whole command: dropping or rewriting it would name a different
/// seat, entry or file than the one the failed invocation used.
#[derive(Debug, Clone)]
#[must_use]
pub struct RerunCommand {
    words: Option<Vec<String>>,
}

impl RerunCommand {
    /// `routectl`, then `--config <path>` when `config_path` is given.
    pub fn routectl(config_path: Option<&Path>) -> Self {
        let command = Self {
            words: Some(vec!["routectl".to_string()]),
        };
        match config_path.map(Path::to_str) {
            None => command,
            Some(Some(path)) => command.word("--config").value(path),
            Some(None) => Self { words: None },
        }
    }

    /// A fixed word of the command: a subcommand or a flag name.
    pub fn word(mut self, word: &'static str) -> Self {
        if let Some(words) = &mut self.words {
            words.push(word.to_string());
        }
        self
    }

    /// An operator-written value, as one exact shell word.
    pub fn value(mut self, value: &str) -> Self {
        let is_exact = has_exact_form(value);
        self.words = self.words.filter(|_| is_exact).map(|mut words| {
            words.push(shell_word(value));
            words
        });
        self
    }

    /// `flag value` when `value` is given, else nothing.
    pub fn option(self, flag: &'static str, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.word(flag).value(value),
            None => self,
        }
    }

    /// `flag` when `is_set`, else nothing.
    pub fn switch(self, flag: &'static str, is_set: bool) -> Self {
        if is_set { self.word(flag) } else { self }
    }

    /// The command line, or `None` when a value had no exact form.
    pub fn render(self) -> Option<String> {
        self.words.map(|words| words.join(" "))
    }
}

/// The recovery phrase: the exact command when there is one, else an
/// instruction to repeat the `same` command the operator already ran.
pub fn instruction(command: Option<String>, same: &str) -> String {
    command.map_or_else(
        || format!("re-run the same `{same}` command"),
        |command| format!("re-run `{command}`"),
    )
}

/// The `routectl login` command that logs stored seat `provider`, labeled
/// `label` (`None` for the default seat), in again against `config_path`
/// (`None` for the default file); `None` when a value has no exact printable
/// form.
pub fn seat_login_command(
    provider: &str,
    label: Option<&str>,
    config_path: Option<&Path>,
) -> Option<String> {
    RerunCommand::routectl(config_path)
        .word("login")
        .value(provider)
        .option("--label", label)
        .render()
}

/// `command` for a sentence that quotes it in backticks, or `None` when it
/// holds a backtick: that would end the quote partway, so the sentence
/// would show part of the command as if it were the whole.
pub fn backtick_quotable(command: Option<String>) -> Option<String> {
    command.filter(|command| !command.contains('`'))
}

/// Why a seat's login or logout command cannot be printed exactly inside a
/// backtick-quoted sentence. Checked in this order, so the first value
/// without an exact form is the one named: a provider without one makes no
/// label fix produce a command, and a label fix comes before a path fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InexactPart {
    /// The seat's label holds a character with no exact printable form.
    Label,
    /// The config file's path has no exact printable form.
    ConfigPath,
    /// Anything else: the provider has no exact form, or every value prints
    /// but one holds a backtick, which would cut the sentence's quote.
    Other,
}

/// The value of a seat's command that keeps it from printing exactly.
pub fn inexact_part(
    provider: &str,
    label: Option<&str>,
    config_path: Option<&Path>,
) -> InexactPart {
    if !has_exact_form(provider) {
        InexactPart::Other
    } else if label.is_some_and(|label| !has_exact_form(label)) {
        InexactPart::Label
    } else if config_path.is_some_and(|path| !path.to_str().is_some_and(has_exact_form)) {
        InexactPart::ConfigPath
    } else {
        InexactPart::Other
    }
}

/// Where a sentence for a seat with no exact command is shown, which decides
/// what it can truthfully say about the seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatSurface {
    /// A seat a provider entry names.
    Configured,
    /// A report that lists stored seats without reading the config.
    Listed,
    /// A stored seat no provider entry names, by its login command.
    Unused,
    /// A stored seat no provider entry names, by its logout command.
    UnusedLogout,
    /// A stored seat, from a run whose config did not load, so whether an
    /// entry names it is unknown.
    ConfigUnloaded,
}

/// For a configured seat whose label has no exact printable form. It names no
/// command, not even a partial one, since one without the seat's exact label
/// would log in a different seat; it names where the label is written (an
/// entry's `credential` or its `account_id_ref`, the one holding this
/// seat's `oauth://` reference) and what a label `routectl login --label`
/// accepts.
pub const NO_EXACT_LOGIN_COMMAND: &str = "this seat's label holds a character that cannot be \
     shown, so its login command cannot be printed; in the provider entry's oauth:// reference, \
     delete the label and type it again using only ASCII letters, digits, hyphens and \
     underscores, then log in with that label";

/// For a seat whose command fails to print only because of the config path.
pub const NO_EXACT_CONFIG_PATH: &str = "the config file's path holds a character that cannot be \
     shown, so this seat's login command cannot be printed; run the login against that same \
     config file";

/// For a seat whose command cannot be printed for any other reason. It claims
/// no cause, since none of the values a user can correct is at fault.
pub const NO_EXACT_COMMAND: &str =
    "this seat's login command cannot be printed exactly, so none is shown";

/// [`NO_EXACT_LOGIN_COMMAND`] for a report that does not read the config.
pub const NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR: &str = "this seat's label holds a character that \
     cannot be shown, so its login command cannot be printed; routectl doctor says what to do for \
     this seat";

/// [`NO_EXACT_LOGIN_COMMAND`] for a run whose config did not load.
pub const NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED: &str = "this seat's label holds a character \
     that cannot be shown, so its login command cannot be printed; once the config loads, \
     routectl doctor says what to do for this seat";

/// [`NO_EXACT_LOGIN_COMMAND`] for a stored seat no provider entry names:
/// changing an entry's label would not reach it.
pub const NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT: &str = "no provider entry uses this seat, so it is \
     safe to leave; its label holds a character that cannot be shown, so its login command \
     cannot be printed";

/// [`NO_EXACT_COMMAND`] for a stored seat no provider entry names.
pub const NO_EXACT_COMMAND_UNUSED_SEAT: &str = "no provider entry uses this seat, so it is safe \
     to leave; its login command cannot be printed exactly";

/// The logout counterpart of [`NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT`].
pub const NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT: &str = "no provider entry uses this seat, so it \
     is safe to leave; its label holds a character that cannot be shown, so its logout command \
     cannot be printed";

/// The logout counterpart of [`NO_EXACT_COMMAND_UNUSED_SEAT`].
pub const NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER: &str = "no provider entry uses this seat, \
     so it is safe to leave; its logout command cannot be printed exactly";

/// The sentence shown on `surface` for a seat whose command cannot be printed
/// because of `part`. None holds a command.
pub const fn no_exact_command_sentence(surface: SeatSurface, part: InexactPart) -> &'static str {
    match (surface, part) {
        (SeatSurface::UnusedLogout, InexactPart::Label) => NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
        (SeatSurface::UnusedLogout, _) => NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER,
        (_, InexactPart::ConfigPath) => NO_EXACT_CONFIG_PATH,
        (SeatSurface::Configured, InexactPart::Label) => NO_EXACT_LOGIN_COMMAND,
        (SeatSurface::Listed, InexactPart::Label) => NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR,
        (SeatSurface::ConfigUnloaded, InexactPart::Label) => NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED,
        (SeatSurface::Unused, InexactPart::Label) => NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT,
        (SeatSurface::Unused, InexactPart::Other) => NO_EXACT_COMMAND_UNUSED_SEAT,
        (
            SeatSurface::Configured | SeatSurface::Listed | SeatSurface::ConfigUnloaded,
            InexactPart::Other,
        ) => NO_EXACT_COMMAND,
    }
}

/// The sentence on `surface` for the seat `provider` + `label` against
/// `config_path`, when its command cannot be printed exactly.
pub fn no_exact_login_sentence(
    provider: &str,
    label: Option<&str>,
    config_path: Option<&Path>,
    surface: SeatSurface,
) -> &'static str {
    no_exact_command_sentence(surface, inexact_part(provider, label, config_path))
}

/// A hint to log a stored seat in again, for a report the operator did not
/// produce by running `routectl login`: an instruction to run `command`
/// followed by `purpose`, else `inexact`, the sentence naming no command. A
/// command holding a backtick is not shown, since it would cut the quote.
pub fn seat_login_hint(command: Option<String>, purpose: &str, inexact: &str) -> String {
    backtick_quotable(command).map_or_else(
        || inexact.to_string(),
        |command| format!("run `{command}` {purpose}"),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// A seat's login command names exactly the stored seat: a label the
    /// shell would split is quoted, and a label or provider holding a
    /// character with no exact printable form gets no command at all.
    ///
    /// Mutation check: make `RerunCommand::value` skip its exactness check ->
    /// the invisible-character rows go red.
    #[test]
    fn a_seat_login_command_is_exact_or_absent() {
        let rows: &[(&str, &str, Option<&str>, Option<&str>)] = &[
            (
                "default seat",
                "anthropic",
                None,
                Some("routectl login anthropic"),
            ),
            (
                "plain label",
                "anthropic",
                Some("work"),
                Some("routectl login anthropic --label work"),
            ),
            (
                "label with a space",
                "anthropic",
                Some("my seat"),
                Some("routectl login anthropic --label 'my seat'"),
            ),
            (
                "label with a single quote and a space",
                "anthropic",
                Some("bob's seat"),
                Some("routectl login anthropic --label 'bob'\\''s seat'"),
            ),
            (
                "label with a colon",
                "anthropic",
                Some("work:eu"),
                Some("routectl login anthropic --label 'work:eu'"),
            ),
            ("label with U+200B", "anthropic", Some("wo\u{200b}rk"), None),
            (
                "label with U+200D",
                "anthropic",
                Some("\u{1f469}\u{200d}\u{1f4bb}"),
                None,
            ),
            (
                "label with U+FE0F",
                "anthropic",
                Some("\u{2764}\u{fe0f}"),
                None,
            ),
            ("label of only U+200B", "anthropic", Some("\u{200b}"), None),
            ("provider with U+200B", "anthro\u{200b}pic", None, None),
        ];
        for (row, provider, label, expected) in rows {
            // Act
            let command = seat_login_command(provider, *label, None);

            // Assert
            assert_eq!(command.as_deref(), *expected, "row `{row}`");
        }
    }

    /// Every sentence for a seat with no exact command, by name.
    const SENTENCES: [(&str, &str); 10] = [
        ("label, configured seat", NO_EXACT_LOGIN_COMMAND),
        ("config path", NO_EXACT_CONFIG_PATH),
        ("other cause", NO_EXACT_COMMAND),
        ("label, listed seat", NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR),
        (
            "label, config unloaded",
            NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED,
        ),
        ("label, unused seat", NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT),
        ("other cause, unused seat", NO_EXACT_COMMAND_UNUSED_SEAT),
        (
            "label, unused seat logout",
            NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
        ),
        (
            "other cause, unused seat logout",
            NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER,
        ),
        ("config path, listed seat", NO_EXACT_CONFIG_PATH),
    ];

    /// With no exact command, the hint names no command at all: no backtick,
    /// no login or logout command line and no flag, in any of the sentences.
    ///
    /// Mutation check: put `run routectl login <provider> --label <label>`
    /// back into [`NO_EXACT_LOGIN_COMMAND`] -> its row goes red.
    #[test]
    fn a_seat_login_hint_without_a_command_names_none() {
        for (row, sentence) in SENTENCES {
            // Act
            let hint = seat_login_hint(None, "to renew this seat", sentence);

            // Assert
            assert_eq!(hint, sentence, "row `{row}`");
            for command in [
                '`'.to_string(),
                "routectl login".into(),
                "routectl logout".into(),
            ] {
                assert!(
                    !hint.contains(&command),
                    "row `{row}` holds {command:?}: {hint}"
                );
            }
            assert!(!hint.contains("--"), "row `{row}` holds a flag: {hint}");
        }
    }

    /// A command holding a backtick is not quoted into the hint, which would
    /// cut the quote partway; the sentence is shown instead.
    ///
    /// Mutation check: drop `backtick_quotable` from `seat_login_hint` ->
    /// red.
    #[test]
    fn a_seat_login_hint_never_quotes_a_command_holding_a_backtick() {
        // Act
        let hint = seat_login_hint(
            seat_login_command("anthropic", Some("a`b"), None),
            "to renew this seat",
            NO_EXACT_COMMAND,
        );

        // Assert
        assert_eq!(hint, NO_EXACT_COMMAND);
    }

    /// The value named as the cause is the one with no exact form: the
    /// provider first (no label fix helps then), then the label, then the
    /// config path; a value that prints but holds a backtick, or a provider
    /// with no exact form, is named as no cause at all.
    ///
    /// Mutation check: drop the provider check from `inexact_part` -> the
    /// provider-and-label row goes red; swap the label and path checks ->
    /// the label-and-path row goes red; drop the path check -> the path rows
    /// go red.
    #[test]
    fn the_inexact_part_is_the_value_with_no_exact_form() {
        let path_zw = Path::new("/srv/rc/my\u{200b}config.toml");
        let path_tick = Path::new("/srv/rc/my`config.toml");
        type Row<'a> = (
            &'a str,
            &'a str,
            Option<&'a str>,
            Option<&'a Path>,
            InexactPart,
        );
        let rows: &[Row<'_>] = &[
            (
                "label with U+200B",
                "anthropic",
                Some("wo\u{200b}rk"),
                None,
                InexactPart::Label,
            ),
            (
                "label with a backtick",
                "anthropic",
                Some("a`b"),
                None,
                InexactPart::Other,
            ),
            (
                "config path with U+200B",
                "anthropic",
                Some("work"),
                Some(path_zw),
                InexactPart::ConfigPath,
            ),
            (
                "default seat, config path with U+200B",
                "anthropic",
                None,
                Some(path_zw),
                InexactPart::ConfigPath,
            ),
            (
                "config path with a backtick",
                "anthropic",
                Some("work"),
                Some(path_tick),
                InexactPart::Other,
            ),
            (
                "provider with U+200B, plain label",
                "anthro\u{200b}pic",
                Some("work"),
                None,
                InexactPart::Other,
            ),
            (
                "provider with U+200B, no label",
                "anthro\u{200b}pic",
                None,
                None,
                InexactPart::Other,
            ),
            (
                "provider and label with U+200B",
                "anthro\u{200b}pic",
                Some("wo\u{200b}rk"),
                None,
                InexactPart::Other,
            ),
            (
                "label and config path with U+200B",
                "anthropic",
                Some("wo\u{200b}rk"),
                Some(path_zw),
                InexactPart::Label,
            ),
        ];
        for (row, provider, label, path, expected) in rows {
            // Act
            let part = inexact_part(provider, *label, *path);

            // Assert
            assert_eq!(part, *expected, "row `{row}`");
        }
    }

    /// Each surface gets the sentence true for it: a label fix only where an
    /// entry names the seat, a pointer to doctor where the config is not read
    /// or did not load, and no cause where the cause is neither the label
    /// nor the config path.
    ///
    /// Mutation check: map `(Configured, Other)` to
    /// [`NO_EXACT_LOGIN_COMMAND`] -> its row goes red; map
    /// `(ConfigUnloaded, Label)` to [`NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT`] ->
    /// its row goes red.
    #[test]
    fn each_surface_gets_the_sentence_true_for_it() {
        use InexactPart::{ConfigPath, Label, Other};
        use SeatSurface::{ConfigUnloaded, Configured, Listed, Unused, UnusedLogout};
        let rows = [
            (Configured, Label, NO_EXACT_LOGIN_COMMAND),
            (Configured, ConfigPath, NO_EXACT_CONFIG_PATH),
            (Configured, Other, NO_EXACT_COMMAND),
            (Listed, Label, NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR),
            (Listed, ConfigPath, NO_EXACT_CONFIG_PATH),
            (Listed, Other, NO_EXACT_COMMAND),
            (
                ConfigUnloaded,
                Label,
                NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED,
            ),
            (ConfigUnloaded, ConfigPath, NO_EXACT_CONFIG_PATH),
            (ConfigUnloaded, Other, NO_EXACT_COMMAND),
            (Unused, Label, NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT),
            (Unused, ConfigPath, NO_EXACT_CONFIG_PATH),
            (Unused, Other, NO_EXACT_COMMAND_UNUSED_SEAT),
            (UnusedLogout, Label, NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT),
            (
                UnusedLogout,
                Other,
                NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER,
            ),
        ];
        for (surface, part, expected) in rows {
            // Act
            let sentence = no_exact_command_sentence(surface, part);

            // Assert
            assert_eq!(sentence, expected, "row {surface:?} {part:?}");
        }
    }
}
