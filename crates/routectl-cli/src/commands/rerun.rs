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
        let is_exact = matches!(render_operator_text(value), Cow::Borrowed(_));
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

/// What to do for a configured seat whose label has no exact printable form.
/// It names no command, not even a partial one, since one without the seat's
/// exact label would log in a different seat; it names where the label is
/// written and what a label `routectl login --label` accepts looks like.
pub const NO_EXACT_LOGIN_COMMAND: &str = "this seat's label holds a character that cannot be \
     shown, so its login command cannot be printed; in the provider entry's credential, change \
     the label to ASCII letters, digits, hyphens and underscores only, then log in with that label";

/// What to do for a seat whose label prints exactly but whose config file
/// path does not.
pub const NO_EXACT_CONFIG_PATH: &str = "the config file's path holds a character that cannot be \
     shown, so this seat's login command cannot be printed; run the login against that same \
     config file";

/// [`NO_EXACT_LOGIN_COMMAND`] for a report that lists stored seats without
/// reading the config, so it cannot tell whether an entry names the seat.
pub const NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR: &str = "this seat's label holds a character that \
     cannot be shown, so its login command cannot be printed; routectl doctor says what to do for \
     this seat";

/// [`NO_EXACT_LOGIN_COMMAND`] for a stored seat no provider entry names:
/// changing an entry's label would not reach it.
pub const NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT: &str = "no provider entry uses this seat, so it is \
     safe to leave; its label holds a character that cannot be shown, so its login command \
     cannot be printed";

/// The logout counterpart of [`NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT`].
pub const NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT: &str = "no provider entry uses this seat, so it \
     is safe to leave; its label holds a character that cannot be shown, so its logout command \
     cannot be printed";

/// The sentence for a seat whose login command has no exact form:
/// [`NO_EXACT_CONFIG_PATH`] when the seat's own command prints exactly
/// without the config file, else `label_sentence`. A label without an exact
/// form wins over a path without one, since fixing the label comes first.
pub fn no_exact_login_sentence(
    provider: &str,
    label: Option<&str>,
    label_sentence: &'static str,
) -> &'static str {
    match backtick_quotable(seat_login_command(provider, label, None)) {
        Some(_) => NO_EXACT_CONFIG_PATH,
        None => label_sentence,
    }
}

/// A hint to log a stored seat in again, for a report the operator did not
/// produce by running `routectl login`: an instruction to run `command`
/// followed by `purpose`, else `inexact`, the sentence naming no command.
pub fn seat_login_hint(command: Option<String>, purpose: &str, inexact: &str) -> String {
    command.map_or_else(
        || inexact.to_string(),
        |command| format!("run `{command}` {purpose}"),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        NO_EXACT_CONFIG_PATH, NO_EXACT_LOGIN_COMMAND, NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR,
        NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT, NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
        no_exact_login_sentence, seat_login_command, seat_login_hint,
    };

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

    /// With no exact command, the hint names no command at all: no backtick,
    /// no login or logout command line and no flag, in any of the sentences.
    ///
    /// Mutation check: put `run routectl login <provider> --label <label>`
    /// back into [`NO_EXACT_LOGIN_COMMAND`] -> its row goes red.
    #[test]
    fn a_seat_login_hint_without_a_command_names_none() {
        let rows = [
            ("configured seat", NO_EXACT_LOGIN_COMMAND),
            ("config path", NO_EXACT_CONFIG_PATH),
            (
                "seat listed without the config",
                NO_EXACT_LOGIN_COMMAND_SEE_DOCTOR,
            ),
            ("unused seat, login", NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT),
            ("unused seat, logout", NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT),
        ];
        for (row, sentence) in rows {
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

    /// A seat with no exact login command gets the sentence for the value
    /// that has no exact form: the label's sentence when the label has none
    /// (whether or not the config path has one), else the config path's.
    ///
    /// Mutation check: return `label_sentence` unconditionally from
    /// `no_exact_login_sentence` -> the path row goes red; return
    /// `NO_EXACT_CONFIG_PATH` unconditionally -> the label rows go red.
    #[test]
    fn a_seat_without_an_exact_command_names_what_has_no_exact_form() {
        let rows: &[(&str, Option<&str>, &str)] = &[
            ("label only", Some("wo\u{200b}rk"), NO_EXACT_LOGIN_COMMAND),
            ("label with a backtick", Some("a`b"), NO_EXACT_LOGIN_COMMAND),
            ("config path only", Some("work"), NO_EXACT_CONFIG_PATH),
            ("default seat, config path only", None, NO_EXACT_CONFIG_PATH),
        ];
        for (row, label, expected) in rows {
            // Act
            let sentence = no_exact_login_sentence("anthropic", *label, NO_EXACT_LOGIN_COMMAND);

            // Assert
            assert_eq!(sentence, *expected, "row `{row}`");
        }
    }
}
