//! Synthetic JWTs for tests of what is read out of a token's claims.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A JWT whose payload is `claims`. The signature is filler: nothing in
/// routectl verifies one.
pub fn unsigned_jwt(claims: &serde_json::Value) -> String {
    let segment = |value: &str| URL_SAFE_NO_PAD.encode(value);
    format!(
        "{}.{}.{}",
        segment(r#"{"alg":"none"}"#),
        segment(&claims.to_string()),
        segment("sig")
    )
}

/// An OpenAI access token whose account claims are `auth`.
pub fn openai_access_token(auth: &serde_json::Value) -> String {
    unsigned_jwt(&serde_json::json!({ "https://api.openai.com/auth": auth }))
}
