//! The needs-attention item for configured models that could not load: the
//! wording and fix of each cause, how failures fold into one item, and which
//! failing token refresh such an item already names.

use std::collections::BTreeMap;

use routectl_auth::oauth::seat_key;
use routectl_auth::{SecretScheme, UnreadableLogins};
use routectl_router::{LoadFailureCause, ModelLoadFailure};

use super::super::served::{SeatFix, UnreadableFile};
use super::{
    ActiveItems, AttentionInputs, AttentionItem, AttentionKind, Draft, RefreshFailure, ViewTarget,
    fold_subject_key, with_refresh,
};
use crate::commands::seat_report::safe;

#[cfg(test)]
#[path = "model_load_tests.rs"]
mod tests;

/// The most model names a folded item's cause spells out.
const MAX_NAMED_MODELS: usize = 3;

const SET_ENV_VAR: &str = "set the variable where routectl runs, then restart routectl";

/// One model that could not load, with what the served config says about its
/// provider entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadFailureSnapshot {
    /// The model, its provider entry and the cause.
    pub failure: ModelLoadFailure,
    /// The credential account the provider entry reads, `None` for a
    /// forwarded credential.
    pub account: Option<String>,
    /// What readmits the provider entry's own credential.
    pub entry_fix: SeatFix,
    /// The file with the stored logins, if the daemon cannot read it now.
    pub unreadable_file: Option<UnreadableFile>,
}

impl LoadFailureSnapshot {
    /// The login the cause names, `None` when the cause is no login's: an
    /// `account_id_ref` can make it another one than the entry's credential.
    fn faulty_login(&self) -> Option<String> {
        match &self.failure.cause {
            LoadFailureCause::LoginNotStored { provider, label }
            | LoadFailureCause::NoAccountId { provider, label } => {
                Some(seat_key(provider, label.as_deref()))
            }
            LoadFailureCause::LoginsUnreadable => self.account.clone(),
            LoadFailureCause::EnvNotSet { .. }
            | LoadFailureCause::SecretFileUnreadable
            | LoadFailureCause::AwsCredentialsUnavailable
            | LoadFailureCause::Other => None,
        }
    }

    /// The bare command that fixes the cause, and the sentence for a fix no
    /// command makes. At most one is set.
    fn fix(&self) -> (Option<String>, Option<String>) {
        let entry = &self.failure.provider_entry;
        let fix = match &self.failure.cause {
            LoadFailureCause::LoginNotStored { provider, label }
            | LoadFailureCause::NoAccountId { provider, label } => SeatFix::Login {
                provider: provider.clone(),
                label: label.clone(),
            }
            .under(self.unreadable_file),
            LoadFailureCause::LoginsUnreadable => {
                let advice = self.unreadable_file.map_or_else(
                    || UnreadableLogins::Damaged.advice(),
                    UnreadableFile::advice,
                );
                return (None, Some(advice));
            }
            LoadFailureCause::EnvNotSet { .. } => return (None, Some(SET_ENV_VAR.to_string())),
            LoadFailureCause::SecretFileUnreadable => SeatFix::Credential {
                entry: entry.clone(),
                scheme: Some(SecretScheme::File.as_prefix()),
            },
            LoadFailureCause::AwsCredentialsUnavailable => self.entry_fix.clone(),
            LoadFailureCause::Other => {
                let correction = format!(
                    "correct provider entry `{}`, then reload the config",
                    safe(entry)
                );
                return (None, Some(correction));
            }
        };
        (fix.bare_command(), fix.correction())
    }
}

fn reason(cause: &LoadFailureCause) -> String {
    match cause {
        LoadFailureCause::LoginNotStored { .. } => "this login is not stored".to_string(),
        LoadFailureCause::LoginsUnreadable => {
            "the file with the stored logins could not be read".to_string()
        }
        LoadFailureCause::NoAccountId { .. } => {
            "no ChatGPT account id is recorded for this login".to_string()
        }
        LoadFailureCause::EnvNotSet { name: Some(name) } => format!("env var {name} not set"),
        LoadFailureCause::EnvNotSet { name: None } => "env var not set".to_string(),
        LoadFailureCause::SecretFileUnreadable => "the secret file could not be read".to_string(),
        LoadFailureCause::AwsCredentialsUnavailable => "aws credentials unavailable".to_string(),
        LoadFailureCause::Other => "routectl's log says why".to_string(),
    }
}

const fn cause_token(cause: &LoadFailureCause) -> &'static str {
    match cause {
        LoadFailureCause::LoginNotStored { .. } => "login_not_stored",
        LoadFailureCause::LoginsUnreadable => "logins_unreadable",
        LoadFailureCause::NoAccountId { .. } => "no_account_id",
        LoadFailureCause::EnvNotSet { .. } => "env_not_set",
        LoadFailureCause::SecretFileUnreadable => "secret_file_unreadable",
        LoadFailureCause::AwsCredentialsUnavailable => "aws_credentials_unavailable",
        LoadFailureCause::Other => "other",
    }
}

/// Whether an item listed here names login `account` as the reason its
/// models did not load, and no model on that login loaded. A refresh failing
/// on it is then the same problem; with a model loaded, that model is
/// affected too and the refresh is a problem of its own.
pub(super) fn names_unloaded_login(inputs: &AttentionInputs, account: &str) -> bool {
    !has_loaded_model(inputs, account)
        && inputs
            .load_failures
            .iter()
            .any(|snapshot| snapshot.faulty_login().as_deref() == Some(account))
}

fn has_loaded_model(inputs: &AttentionInputs, account: &str) -> bool {
    inputs
        .routes
        .iter()
        .any(|route| route.account.as_deref() == Some(account))
}

/// The Accounts view while it shows `account` as failed to load: the account
/// is configured and no model on it loaded. Otherwise nothing there tells of
/// the failure.
fn view_of(inputs: &AttentionInputs, account: Option<&str>) -> Option<ViewTarget> {
    let account = account?;
    let is_configured = inputs
        .accounts
        .iter()
        .any(|snapshot| snapshot.account == account);
    (is_configured && !has_loaded_model(inputs, account))
        .then_some(AttentionKind::ModelNotLoaded.target())
}

/// One item per provider entry and cause, naming every model it kept from
/// loading.
pub(super) fn model_items(inputs: &AttentionInputs, out: &mut ActiveItems) {
    let mut folds: BTreeMap<(&str, &'static str), Vec<&LoadFailureSnapshot>> = BTreeMap::new();
    for snapshot in &inputs.load_failures {
        let failure = &snapshot.failure;
        folds
            .entry((failure.provider_entry.as_str(), cause_token(&failure.cause)))
            .or_default()
            .push(snapshot);
    }
    out.items.extend(
        folds
            .iter()
            .map(|((entry, token), failed)| model_item(inputs, entry, token, failed)),
    );
}

fn model_item(
    inputs: &AttentionInputs,
    entry: &str,
    token: &str,
    failed: &[&LoadFailureSnapshot],
) -> AttentionItem {
    let kind = AttentionKind::ModelNotLoaded;
    let mut models: Vec<String> = failed
        .iter()
        .map(|snapshot| snapshot.failure.model.clone())
        .collect();
    models.sort();
    let first = failed[0];
    let reason = reason(&first.failure.cause);
    let (subject, cause, verdict_cause) = match models.as_slice() {
        [model] => (model.clone(), format!("Failed to load: {reason}"), None),
        several => {
            let (cause, verdict_cause) = several_failed(several, &reason);
            (entry.to_string(), cause, Some(verdict_cause))
        }
    };
    let refresh = first
        .faulty_login()
        .as_deref()
        .and_then(|account| folded_refresh(inputs, account));
    let (fix, remediation) = first.fix();
    let item = Draft {
        account: first.account.clone(),
        cause,
        raw_token: with_refresh(format!("{} ({token})", kind.as_str()), refresh),
        fix,
        remediation,
        targets: Some(models),
        ..Draft::for_subject(kind, &fold_subject_key(entry, token), &subject)
    }
    .finish();
    AttentionItem {
        target: view_of(inputs, first.account.as_deref()),
        verdict_cause,
        ..item
    }
}

fn folded_refresh<'a>(inputs: &'a AttentionInputs, account: &str) -> Option<&'a RefreshFailure> {
    inputs
        .accounts
        .iter()
        .find(|snapshot| snapshot.account == account)
        .filter(|_| names_unloaded_login(inputs, account))?
        .refresh_failure
        .as_ref()
}

/// The cause of an item over several models, and its verdict form: without
/// the names, and the reason in brackets because the verdict can go on after
/// it.
fn several_failed(models: &[String], reason: &str) -> (String, String) {
    let counted = format!("{} models failed to load", models.len());
    (
        format!("{counted}: {reason} ({})", named(models)),
        format!("{counted} ({reason})"),
    )
}

fn named(models: &[String]) -> String {
    match models.split_at_checked(MAX_NAMED_MODELS) {
        Some((named, rest)) if !rest.is_empty() => {
            format!("{} and {} more", named.join(", "), rest.len())
        }
        _ => models.join(", "),
    }
}
