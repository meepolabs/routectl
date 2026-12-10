//! Test-only credential-store fixtures shared by the probe and doctor tests:
//! a `credentials.json` written with made-up tokens for the seats a case
//! needs.

use std::path::Path;

/// One stored seat: its key (`<vendor>` or `<vendor>#<label>`), when its
/// access token expires, and whether a refresh token is stored with it.
pub struct Seat<'a> {
    pub key: &'a str,
    pub expires_at: u64,
    pub refresh: bool,
}

/// Write a credentials.json holding `seats` at 0600 (the store refuses a
/// world-readable file). Every token is a made-up value.
pub fn seed_seats(path: &Path, seats: &[Seat<'_>]) {
    let providers: serde_json::Map<String, serde_json::Value> = seats
        .iter()
        .map(|seat| {
            let record = serde_json::json!({
                "access_token": "tok-not-real",
                "refresh_token": if seat.refresh { "rtok-not-real" } else { "" },
                "token_type": "Bearer",
                "expires_at_unix": seat.expires_at,
                "scopes": ["user:inference"],
                "account": { "email": "a@example.com", "account_id": "acct-x" },
                "obtained_at_unix": 0,
            });
            (seat.key.to_string(), record)
        })
        .collect();
    let file = serde_json::json!({ "schema_version": 1, "providers": providers });
    std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
