//! Payload decoding of a JWT, without verification.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// Why a token has no readable JWT payload.
#[derive(Debug, thiserror::Error)]
pub enum JwtPayloadError {
    /// The token does not have three non-empty segments.
    #[error("not a JWT")]
    NotAJwt,
    /// The payload segment is not unpadded base64url.
    #[error("JWT payload base64 decode: {0}")]
    Base64(#[from] base64::DecodeError),
}

/// The decoded payload segment of a JWT (`header.payload.signature`, all
/// three non-empty, payload base64url without padding). Further segments are
/// ignored.
///
/// Decode only: the signature is NOT verified and no claim is validated.
/// Callers must treat the result as untrusted hints, never as an
/// authorization decision.
pub fn decode_payload(jwt: &str) -> Result<Vec<u8>, JwtPayloadError> {
    let mut parts = jwt.split('.');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(h), Some(p), Some(s)) if !h.is_empty() && !p.is_empty() && !s.is_empty() => {
            Ok(URL_SAFE_NO_PAD.decode(p)?)
        }
        _ => Err(JwtPayloadError::NotAJwt),
    }
}
