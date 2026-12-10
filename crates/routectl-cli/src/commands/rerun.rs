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

/// What to do for a seat whose login command has no exact printable form.
/// It names no command, not even a partial one, since one without the seat's
/// label or config file would log in a different seat.
pub const NO_EXACT_LOGIN_COMMAND: &str =
    "log this seat in again (its exact login command cannot be printed)";

/// A hint to log a stored seat in again, for a report the operator did not
/// produce by running `routectl login`: an instruction to run `command`
/// followed by `purpose`, else [`NO_EXACT_LOGIN_COMMAND`].
pub fn seat_login_hint(command: Option<String>, purpose: &str) -> String {
    command.map_or_else(
        || NO_EXACT_LOGIN_COMMAND.to_string(),
        |command| format!("run `{command}` {purpose}"),
    )
}

#[cfg(test)]
mod tests {
    use super::{NO_EXACT_LOGIN_COMMAND, seat_login_command, seat_login_hint};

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

    /// With no exact command, the hint names no command at all.
    #[test]
    fn a_seat_login_hint_without_a_command_names_none() {
        // Act
        let hint = seat_login_hint(None, "to renew this seat");

        // Assert
        assert_eq!(hint, NO_EXACT_LOGIN_COMMAND);
        assert!(!hint.contains('`') && !hint.contains("routectl"), "{hint}");
    }
}
