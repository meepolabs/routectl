//! `routectl logout <provider> [--label <name>]` -- remove a
//! provider's tokens from `~/.config/routectl/credentials.json`. Without
//! `--label`, removes the default (unlabeled) seat -- today's behavior.
//! With `--label`, removes only that one seat and leaves sibling seats
//! (including the default) intact, so an operator who added a pool is not
//! surprised by a bare `logout` wiping every seat. First-time logout (no
//! record present) is not an error: the operator may have run `logout`
//! before `login`, or be cleaning up a half-completed flow.

use routectl_auth::OAuthStore;
use routectl_auth::oauth::types::seat_key;
use routectl_core::{Error, Result};

use crate::commands::seat::{validate_label, with_retry_hint};

pub async fn run(provider: &str, label: Option<&str>) -> Result<()> {
    let label = validate_label(label)?;
    let store = OAuthStore::open_default()
        .await
        .map_err(|e| Error::Auth(e.to_string()))?;
    logout_with(&store, provider, label).await
}

/// [`run`] against an already-open `store`.
async fn logout_with(store: &OAuthStore, provider: &str, label: Option<&str>) -> Result<()> {
    let seat = seat_key(provider, label);
    let removed = store
        .logout(&seat)
        .await
        .map_err(|e| Error::Auth(with_retry_hint(&e)))?;
    if removed {
        println!(
            "Logged out of {seat}. Credentials removed from {}.",
            store.path().display()
        );
    } else {
        println!("No credentials found for {seat}; nothing to remove.");
    }
    Ok(())
}

#[cfg(test)]
#[path = "locked_credentials_tests.rs"]
mod locked_credentials_tests;
