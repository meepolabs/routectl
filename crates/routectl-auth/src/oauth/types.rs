//! On-disk and in-memory shapes for the OAuth credential store.
//!
//! `CredentialsFile` is the JSON document at
//! `~/.config/routectl/credentials.json`. `TokenRecord` is one
//! provider's bundle inside it. The schema is versioned (`SCHEMA_VERSION`);
//! mismatches are a fatal error with operator guidance, not a silent
//! migration -- the file is regenerable via `routectl login`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use routectl_core::render_operator_text;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroize;

/// Bumped on any incompatible schema change. Reader rejects any
/// version it does not understand; the operator is told to
/// re-`routectl login` (the file is always regenerable, so a forced
/// re-login is a strict improvement over silent translation bugs).
pub const SCHEMA_VERSION: u32 = 1;

/// The most time before its expiry at which a token is renewed. Matches the
/// 5-minute lead of codex CLI (`codex-rs/login/src/auth/manager.rs:87`):
/// wide enough that the refresh POST and the atomic disk write complete
/// before expiry on a healthy network.
pub(crate) const REFRESH_LEAD_SECS: u64 = 300;

/// The least time a stored token must have left to be sent when it could not
/// be renewed ahead of its expiry: enough for the request to reach the
/// upstream first.
const SEND_MARGIN_SECS: u64 = 10;

/// The life of a token whose own life is unknown. Long enough that a working
/// login is not renewed for every request; bounded, because an upstream that
/// answers an expired token with something other than a 401 would otherwise
/// never have it renewed.
const ASSUMED_LIFE_SECS: u64 = 3600;

/// Shared "now in unix seconds" helper for the OAuth subsystem.
/// One implementation, used by `OAuthStore`, the Anthropic flow's
/// token decoder, and `routectl whoami`. Saturates to 0 on systems
/// whose clock is set before 1970 (pathological but possible in
/// containers); there no stored token reads as expired, and only the
/// upstream's 401 has one renewed.
///
/// Wall-clock dependency: reads the system clock, NOT a monotonic
/// source. OAuth `expires_at_unix` decisions depend on this value;
/// if the system clock skews (broken NTP, manual clock change, VM
/// pause/resume), the router may treat valid tokens as expired or
/// expired tokens as valid. In production, ensure NTP sync.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Newtype wrapping a sensitive `String` so that:
/// - `Debug` redacts the inner value, so a record embedding it prints
///   no token bytes; identity fields are kept out by each record's own
///   `Debug`
/// - `Drop` zeroizes the inner buffer (so freed allocations do not
///   leave token bytes lingering in the heap)
/// - `Serialize`/`Deserialize` round-trip the raw String (the on-disk
///   credentials.json must contain the actual token)
///
/// The accessor `expose` returns `&str` for read sites that genuinely
/// need the value (auth header construction, refresh POST). All other
/// code should treat it as opaque.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretToken(String);

impl SecretToken {
    /// Construct from any `Into<String>`.
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    /// Read the raw token. The name is loud on purpose: every call site
    /// is a place a reviewer must check is not a logging or display path.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

impl Drop for SecretToken {
    fn drop(&mut self) {
        // Zeroize via `zeroize::Zeroize`. Best-effort: the compiler may
        // still leave intermediate copies on the stack of code that
        // moved the SecretToken, but the heap-resident inner buffer
        // (the long-lived copy that lives across the credentials-file
        // load + the lifetime of the in-memory cache) is overwritten.
        self.0.zeroize();
    }
}

impl Serialize for SecretToken {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de> Deserialize<'de> for SecretToken {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(SecretToken)
    }
}

/// One provider's token bundle. All fields are stored verbatim from
/// the upstream token endpoint response. `expires_at_unix` is
/// computed at exchange time as `now + expires_in` so a clock jump on
/// disk does not corrupt validity.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub struct TokenRecord {
    /// Access token presented to the upstream provider.
    pub access_token: SecretToken,
    /// Refresh token used to renew the access token near expiry.
    pub refresh_token: SecretToken,

    /// Token type reported by the endpoint (defaults to `Bearer`).
    #[serde(default = "default_token_type")]
    pub token_type: String,

    /// Absolute Unix timestamp (seconds) of access_token expiry, as the
    /// provider stated it. Readers ask [`TokenRecord::expiry`], which also
    /// covers a token whose life is unknown.
    pub(crate) expires_at_unix: u64,

    /// Scopes the access_token was granted.
    #[serde(default)]
    pub scopes: Vec<String>,

    /// Operator-facing identity bits (email, account_id) shown by
    /// `routectl whoami`. Pulled from the token endpoint response or
    /// from id_token claims (best-effort -- never trusted for auth,
    /// purely for display).
    #[serde(default)]
    pub account: AccountInfo,

    /// Absolute Unix timestamp of when the token was issued: each provider
    /// flow reads the local clock as it decodes the token response. The
    /// token's life counts from here, and `routectl whoami` shows it.
    pub obtained_at_unix: u64,

    /// Stable per-credential session id (UUIDv4) used in the
    /// `session-id` HTTP header on outbound openai-responses requests
    /// when the bearer is a chatgpt-oauth JWT. Mirrors codex CLI's
    /// `ModelClientState::session_id` -- routectl stamps one value per
    /// credential lifetime so requests share a stable session, mirroring
    /// the codex CLI session id.
    ///
    /// Generated lazily on first use (factory-driven backfill) for
    /// records minted by routectl < v0.7.1 that pre-date this field;
    /// regenerated only on a fresh `routectl login codex`. Optional in
    /// the on-disk shape so older binaries continue to parse credentials
    /// minted by newer ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,

    /// Cloud Code project id resolved for this credential (e.g.
    /// `projects/<id>`). Populated by the Gemini provider on first use
    /// and persisted so subsequent startups skip the resolution round
    /// trip. Optional in the on-disk shape so older binaries (and
    /// credentials minted before Cloud Code support) continue to parse
    /// without error. None means "not yet resolved".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_project_id: Option<String>,
}

fn default_token_type() -> String {
    "Bearer".into()
}

/// `token_type` is free text from the token endpoint, so `Debug` shows a
/// fixed label: `Bearer` (compared case-insensitively, as OAuth does) or
/// `[OTHER]`.
const fn token_type_label(token_type: &str) -> &'static str {
    if token_type.eq_ignore_ascii_case("bearer") {
        "Bearer"
    } else {
        "[OTHER]"
    }
}

impl fmt::Debug for TokenRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenRecord")
            .field("access_token", &!self.access_token.expose().is_empty())
            .field("refresh_token", &!self.refresh_token.expose().is_empty())
            .field("token_type", &token_type_label(&self.token_type))
            .field("expires_at_unix", &self.expires_at_unix)
            .field("scope_count", &self.scopes.len())
            .field("account", &self.account)
            .field("obtained_at_unix", &self.obtained_at_unix)
            .field("session_id", &self.session_id.is_some())
            .field("cloud_project_id", &self.cloud_project_id.is_some())
            .finish()
    }
}

/// Operator-facing identity bits associated with a credential, shown by
/// `routectl whoami`. Best-effort and never trusted for authentication.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct AccountInfo {
    /// Account email, when known.
    #[serde(default)]
    pub email: Option<String>,
    /// Stable account identifier, when known.
    #[serde(default)]
    pub account_id: Option<String>,
}

impl fmt::Debug for AccountInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountInfo")
            .field("email", &self.email.is_some())
            .field("account_id", &self.account_id.is_some())
            .finish()
    }
}

impl TokenRecord {
    /// What a command that has just obtained a token says in place of its
    /// expiry when [`Self::has_known_life`] is false.
    pub const UNKNOWN_LIFE: &str = "lifetime unknown; assumed to expire in ~1h";

    /// Whether the token's life is known: it has a stated expiry, and that
    /// lies after its time of issue.
    pub const fn has_known_life(&self) -> bool {
        self.expires_at_unix > self.obtained_at_unix
    }

    const fn life(&self) -> u64 {
        if self.has_known_life() {
            self.expires_at_unix - self.obtained_at_unix
        } else {
            ASSUMED_LIFE_SECS
        }
    }

    /// When the access token expires, in Unix seconds. A token whose life is
    /// unknown is taken to live one hour from its time of issue.
    pub const fn expiry(&self) -> u64 {
        self.obtained_at_unix.saturating_add(self.life())
    }

    /// Whether the access token has expired by [`Self::expiry`].
    pub const fn is_expired(&self, now_unix: u64) -> bool {
        self.expiry() <= now_unix
    }

    /// Whether the access token is to be renewed before it is used again:
    /// less than five minutes are left until [`Self::expiry`], or less than
    /// half of the token's life where that is shorter.
    pub const fn is_due(&self, now_unix: u64) -> bool {
        let left = self.expiry().saturating_sub(now_unix);
        left < REFRESH_LEAD_SECS && left * 2 < self.life()
    }

    /// Whether a request can still go out with the access token although it
    /// was not renewed when it was due.
    pub(crate) const fn outlives_a_send(&self, now_unix: u64) -> bool {
        self.expiry().saturating_sub(now_unix) >= SEND_MARGIN_SECS
    }

    /// True when this seat can serve or renew a request without a fresh
    /// login: the access token is unexpired ([`Self::is_expired`], which a
    /// token that is merely due is not) OR a refresh token is stored to
    /// renew it. The single per-seat usability predicate: every read-only
    /// diagnostic derives a seat's state from here so one credential never
    /// renders two conflicting states across a report.
    pub fn is_locally_usable(&self, now_unix: u64) -> bool {
        !self.is_expired(now_unix) || self.has_refresh_token()
    }

    /// Whether a refresh token is stored. A login minted without one keeps
    /// an empty string.
    pub(crate) fn has_refresh_token(&self) -> bool {
        !self.refresh_token.expose().is_empty()
    }
}

/// Compose the `credentials.json` map key for a provider seat. An
/// unlabeled seat is the bare provider name (`"anthropic"`); a labeled
/// seat joins provider and label with `#` (`"anthropic#seat-b"`). The
/// form deliberately mirrors `SecretRef::OAuth`'s `Display` (the part
/// after `oauth://`) so a key and the ref that points at it agree
/// byte-for-byte.
pub fn seat_key(provider: &str, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("{provider}#{label}"),
        None => provider.to_string(),
    }
}

/// How an operator-facing message names the seat key `seat`: the key in
/// backticks when it prints exactly as written, else a phrase naming the
/// provider alone. Printing the key with its unprintable characters
/// stripped would name a different seat.
pub(crate) fn seat_description(seat: &str) -> String {
    match render_operator_text(seat) {
        Cow::Borrowed(seat) => format!("`{seat}`"),
        Cow::Owned(_) => {
            let provider = seat.split_once('#').map_or(seat, |(provider, _)| provider);
            format!(
                "the seat for `{}` whose label holds characters that cannot be printed",
                render_operator_text(provider)
            )
        }
    }
}

/// On-disk schema for credentials.json. One file holds all providers
/// under a `providers` map; atomic-rename of one file is simpler than
/// coordinating multiple, and `routectl whoami` reads everything in
/// one stat+parse.
///
/// NO MIGRATION for labeled seats: the on-disk shape stays a
/// `BTreeMap<String, TokenRecord>` and `SCHEMA_VERSION` stays 1. A
/// labeled seat is just an additional string key of the form
/// `provider#label`; the unlabeled/default seat keeps the bare
/// `provider` key. An old single-seat file therefore parses
/// identically, and the get/upsert/remove accessors already take the
/// composite key verbatim (the key is just a string).
#[derive(Clone, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CredentialsFile {
    /// On-disk schema version.
    pub schema_version: u32,
    /// Stored records keyed by provider seat.
    #[serde(default)]
    pub providers: BTreeMap<String, TokenRecord>,
}

/// Seat keys carry operator-chosen labels after `#`, so `Debug` shows how
/// many seats there are, not which.
impl fmt::Debug for CredentialsFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialsFile")
            .field("schema_version", &self.schema_version)
            .field("seat_count", &self.providers.len())
            .finish()
    }
}

impl Default for CredentialsFile {
    fn default() -> Self {
        Self::empty()
    }
}

impl CredentialsFile {
    /// Construct an empty credentials file at the current schema version.
    pub const fn empty() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            providers: BTreeMap::new(),
        }
    }

    /// Look up the record for a provider seat key.
    pub fn get(&self, provider: &str) -> Option<&TokenRecord> {
        self.providers.get(provider)
    }

    /// Insert or replace the record for a provider seat key.
    pub fn upsert(&mut self, provider: &str, rec: TokenRecord) {
        self.providers.insert(provider.into(), rec);
    }

    /// Remove and return the record for a provider seat key.
    pub fn remove(&mut self, provider: &str) -> Option<TokenRecord> {
        self.providers.remove(provider)
    }

    /// Enumerate the seat keys belonging to one provider, ordered with
    /// the unlabeled/default seat first (when present) and labeled seats
    /// after it in sorted order. The unlabeled seat is the bare provider
    /// key; labeled seats are keys of the form `provider#label`.
    ///
    /// The `#` separator is load-bearing: matching the exact bare key OR
    /// keys prefixed with `provider#` avoids colliding with a sibling
    /// provider whose name merely starts with this one (e.g. asking for
    /// `"anthropic"` must not pull in `"anthropic-eu"`). The backing map
    /// is a `BTreeMap`, so the labeled keys already iterate in sorted
    /// order; we only need to lift the bare key to the front.
    pub fn seats_for_provider(&self, provider: &str) -> Vec<String> {
        let labeled_prefix = format!("{provider}#");
        let mut seats = Vec::new();
        if self.providers.contains_key(provider) {
            seats.push(provider.to_string());
        }
        for key in self.providers.keys() {
            if key.starts_with(&labeled_prefix) {
                seats.push(key.clone());
            }
        }
        seats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec_at(expires_at: u64) -> TokenRecord {
        TokenRecord {
            access_token: SecretToken::new("tok"),
            refresh_token: SecretToken::new("rtok"),
            token_type: "Bearer".into(),
            expires_at_unix: expires_at,
            scopes: vec!["user:inference".into()],
            account: AccountInfo::default(),
            obtained_at_unix: 0,
            session_id: None,
            cloud_project_id: None,
        }
    }

    fn rec_issued(obtained_at: u64, expires_at: u64) -> TokenRecord {
        TokenRecord {
            obtained_at_unix: obtained_at,
            ..rec_at(expires_at)
        }
    }

    #[test]
    fn a_token_is_due_five_minutes_or_half_its_life_before_its_expiry() {
        const ISSUED: u64 = 1_000_000;
        //  name, obtained_at, expires_at, expiry, seconds left when first due
        #[rustfmt::skip]
        let rows = [
            ("an hour", ISSUED, ISSUED + 3600, ISSUED + 3600, 299),
            ("ten minutes", ISSUED, ISSUED + 600, ISSUED + 600, 299),
            ("just under ten minutes", ISSUED, ISSUED + 598, ISSUED + 598, 298),
            ("200 seconds", ISSUED, ISSUED + 200, ISSUED + 200, 99),
            ("an odd life", ISSUED, ISSUED + 201, ISSUED + 201, 100),
            ("one second", ISSUED, ISSUED + 1, ISSUED + 1, 0),
            ("no time of issue", 0, ISSUED, ISSUED, 299),
            ("no expiry", ISSUED, 0, ISSUED + 3600, 299),
            ("expires as it is issued", ISSUED, ISSUED, ISSUED + 3600, 299),
            ("expires before it is issued", ISSUED, ISSUED - 1, ISSUED + 3600, 299),
        ];
        for (name, obtained_at, expires_at, expiry, left) in rows {
            let rec = rec_issued(obtained_at, expires_at);
            assert_eq!(rec.expiry(), expiry, "{name}");
            assert!(!rec.is_due(expiry - left - 1), "{name}: due too early");
            assert!(rec.is_due(expiry - left), "{name}: due too late");
            assert!(!rec.is_expired(expiry - 1), "{name}: expired too early");
            assert!(rec.is_expired(expiry), "{name}: expired too late");
        }
    }

    /// The rule before a token's own life counted.
    const fn was_due(rec: &TokenRecord, now: u64) -> bool {
        rec.expires_at_unix.saturating_sub(now) < 300
    }

    #[test]
    fn no_token_is_due_or_expired_earlier_than_under_a_fixed_lead() {
        const NOW: u64 = 1_800_000_000;
        const OFFSETS: [i64; 21] = [
            -100_000_000,
            -86_400,
            -7200,
            -3601,
            -3600,
            -3301,
            -3300,
            -301,
            -300,
            -100,
            -1,
            0,
            1,
            100,
            299,
            300,
            301,
            599,
            600,
            3600,
            100_000_000,
        ];
        let times: Vec<u64> = OFFSETS
            .iter()
            .map(|offset| NOW.saturating_add_signed(*offset))
            .chain([0, 1, u64::MAX])
            .collect();
        let (mut still_due, mut no_longer_due, mut still_not_due) = (0, 0, 0);

        for &obtained_at in &times {
            for &expires_at in &times {
                let rec = rec_issued(obtained_at, expires_at);
                for &now in &times {
                    let case = format!("issued {obtained_at}, expires {expires_at}, now {now}");
                    match (was_due(&rec, now), rec.is_due(now)) {
                        (true, true) => still_due += 1,
                        (true, false) => no_longer_due += 1,
                        (false, false) => still_not_due += 1,
                        (false, true) => panic!("due earlier than before: {case}"),
                    }
                    assert!(
                        !rec.is_expired(now) || rec.is_due(now),
                        "expired but not due: {case}"
                    );
                    assert!(
                        !rec.is_expired(now) || rec.expires_at_unix <= now,
                        "expired earlier than before: {case}"
                    );
                }
            }
        }

        assert!(
            still_due > 0 && no_longer_due > 0 && still_not_due > 0,
            "the grid must reach every outcome: {still_due}, {no_longer_due}, {still_not_due}"
        );
    }

    fn rec_no_refresh(expires_at: u64) -> TokenRecord {
        let mut rec = rec_at(expires_at);
        rec.refresh_token = SecretToken::new("");
        rec
    }

    #[test]
    fn is_locally_usable_true_when_unexpired() {
        assert!(rec_no_refresh(1000).is_locally_usable(500));
    }

    #[test]
    fn is_locally_usable_true_when_expired_with_refresh() {
        assert!(rec_at(500).is_locally_usable(1000));
    }

    #[test]
    fn is_locally_usable_false_when_expired_and_no_refresh() {
        assert!(!rec_no_refresh(500).is_locally_usable(1000));
    }

    #[test]
    fn is_locally_usable_false_at_exact_expiry_without_refresh() {
        // Equality is expired, not usable.
        assert!(!rec_no_refresh(1000).is_locally_usable(1000));
    }

    #[test]
    fn the_words_for_an_unknown_life_name_the_life_assumed_for_it() {
        let hours = rec_issued(1_000_000, 0).expiry() - 1_000_000;
        assert!(TokenRecord::UNKNOWN_LIFE.ends_with(&format!(" ~{}h", hours / 3600)));
    }

    #[test]
    fn is_locally_usable_for_an_hour_when_the_life_is_unknown() {
        let rec = TokenRecord {
            obtained_at_unix: 10_000,
            ..rec_no_refresh(0)
        };
        assert!(rec.is_locally_usable(13_599));
        assert!(!rec.is_locally_usable(13_600));
    }

    #[test]
    fn upsert_and_remove_round_trip() {
        let mut cf = CredentialsFile::empty();
        assert!(cf.get("anthropic").is_none());
        cf.upsert("anthropic", rec_at(1000));
        assert_eq!(cf.get("anthropic").unwrap().expires_at_unix, 1000);
        let removed = cf.remove("anthropic").unwrap();
        assert_eq!(removed.expires_at_unix, 1000);
        assert!(cf.get("anthropic").is_none());
    }

    #[test]
    fn json_round_trip_preserves_all_fields() {
        let mut cf = CredentialsFile::empty();
        cf.upsert(
            "anthropic",
            TokenRecord {
                access_token: SecretToken::new("sk-ant-oat01-XYZ"),
                refresh_token: SecretToken::new("rtok-ABC"),
                token_type: "Bearer".into(),
                expires_at_unix: 1_900_000_000,
                scopes: vec!["user:profile".into(), "user:inference".into()],
                account: AccountInfo {
                    email: Some("u@example.com".into()),
                    account_id: Some("acc-123".into()),
                },
                obtained_at_unix: 1_899_000_000,
                session_id: None,
                cloud_project_id: None,
            },
        );
        let json = serde_json::to_string(&cf).unwrap();
        let parsed: CredentialsFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.schema_version, SCHEMA_VERSION);
        assert_eq!(parsed.providers.len(), 1);
        let p = parsed.get("anthropic").unwrap();
        assert_eq!(p.access_token.expose(), "sk-ant-oat01-XYZ");
        assert_eq!(p.scopes.len(), 2);
        assert_eq!(p.account.email.as_deref(), Some("u@example.com"));
    }

    #[test]
    fn unknown_extra_fields_are_tolerated_at_record_level() {
        // Future schema additions (e.g. `id_token`) must round-trip
        // through older binaries without rejecting the file outright.
        // Serde's default is to drop unknown fields silently when
        // deserializing into structs without `deny_unknown_fields`.
        let json = r#"{
            "schema_version": 1,
            "providers": {
                "anthropic": {
                    "access_token": "tok",
                    "refresh_token": "rtok",
                    "expires_at_unix": 100,
                    "obtained_at_unix": 50,
                    "id_token": "future-field-routectl-does-not-know"
                }
            }
        }"#;
        let parsed: CredentialsFile = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.providers["anthropic"].access_token.expose(), "tok");
    }

    #[test]
    fn debug_redacts_secret_token() {
        let t = SecretToken::new("super-secret-token-value");
        let dbg = format!("{t:?}");
        assert!(!dbg.contains("super-secret"), "debug leaked: {dbg}");
        assert!(dbg.contains("REDACTED"), "expected REDACTED, got: {dbg}");
    }

    #[test]
    fn seat_key_unlabeled_is_bare_provider() {
        // Arrange / Act
        let key = seat_key("anthropic", None);
        // Assert
        assert_eq!(key, "anthropic");
    }

    #[test]
    fn seat_key_labeled_is_hash_joined() {
        // Arrange / Act
        let key = seat_key("anthropic", Some("seat-b"));
        // Assert
        assert_eq!(key, "anthropic#seat-b");
    }

    fn file_with_keys(keys: &[&str]) -> CredentialsFile {
        let mut cf = CredentialsFile::empty();
        for k in keys {
            cf.upsert(k, rec_at(1000));
        }
        cf
    }

    #[test]
    fn seats_for_provider_returns_default_plus_labels_sorted() {
        // Arrange
        let cf = file_with_keys(&["anthropic", "anthropic#seat-b", "anthropic#a", "codex"]);
        // Act
        let seats = cf.seats_for_provider("anthropic");
        // Assert: default first, labels sorted, "codex" excluded.
        assert_eq!(seats, vec!["anthropic", "anthropic#a", "anthropic#seat-b"]);
    }

    #[test]
    fn seats_for_provider_single_unlabeled_returns_one() {
        // Arrange
        let cf = file_with_keys(&["anthropic"]);
        // Act
        let seats = cf.seats_for_provider("anthropic");
        // Assert
        assert_eq!(seats, vec!["anthropic"]);
    }

    #[test]
    fn seats_for_provider_labels_only_no_default() {
        // Arrange: labeled seats only, no bare default key.
        let cf = file_with_keys(&["anthropic#a", "anthropic#b"]);
        // Act
        let seats = cf.seats_for_provider("anthropic");
        // Assert
        assert_eq!(seats, vec!["anthropic#a", "anthropic#b"]);
    }

    #[test]
    fn seats_for_provider_does_not_match_prefix_sibling() {
        // Arrange: a sibling provider whose name starts with the query.
        let cf = file_with_keys(&["anthropic", "anthropic-eu", "anthropic-eu#a"]);
        // Act
        let seats = cf.seats_for_provider("anthropic");
        // Assert: the `#` separator prevents the prefix collision; the
        // bare "anthropic-eu" and its labeled seat are excluded.
        assert_eq!(seats, vec!["anthropic"]);
    }

    #[test]
    fn old_single_seat_json_parses_unchanged() {
        // Arrange: a single-provider credentials.json as written by an
        // older binary -- one bare provider key, schema_version 1.
        let json = r#"{
            "schema_version": 1,
            "providers": {
                "anthropic": {
                    "access_token": "tok",
                    "refresh_token": "rtok",
                    "expires_at_unix": 1900000000,
                    "scopes": ["user:inference"],
                    "obtained_at_unix": 1899000000
                }
            }
        }"#;
        // Act
        let parsed: CredentialsFile = serde_json::from_str(json).unwrap();
        // Assert: schema unchanged, the record round-trips intact.
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.providers.len(), 1);
        let rec = parsed.get("anthropic").unwrap();
        assert_eq!(rec.access_token.expose(), "tok");
        assert_eq!(rec.refresh_token.expose(), "rtok");
        assert_eq!(rec.expires_at_unix, 1_900_000_000);
        assert_eq!(rec.obtained_at_unix, 1_899_000_000);
        assert_eq!(rec.scopes, vec!["user:inference".to_string()]);
    }

    #[test]
    fn cloud_project_id_round_trips_when_present() {
        // Arrange: a record with cloud_project_id set.
        let mut cf = CredentialsFile::empty();
        cf.upsert(
            "anthropic",
            TokenRecord {
                access_token: SecretToken::new("tok"),
                refresh_token: SecretToken::new("rtok"),
                token_type: "Bearer".into(),
                expires_at_unix: 1_900_000_000,
                scopes: vec![],
                account: AccountInfo::default(),
                obtained_at_unix: 1_899_000_000,
                session_id: None,
                cloud_project_id: Some("projects/my-gcp-project".into()),
            },
        );
        // Act
        let json = serde_json::to_string(&cf).unwrap();
        let parsed: CredentialsFile = serde_json::from_str(&json).unwrap();
        // Assert
        assert_eq!(
            parsed.get("anthropic").unwrap().cloud_project_id.as_deref(),
            Some("projects/my-gcp-project")
        );
        assert!(json.contains("cloud_project_id"));
    }

    #[test]
    fn cloud_project_id_defaults_to_none_when_absent_in_json() {
        // Arrange: JSON without cloud_project_id (older binary's output).
        let json = r#"{
            "schema_version": 1,
            "providers": {
                "anthropic": {
                    "access_token": "tok",
                    "refresh_token": "rtok",
                    "expires_at_unix": 1900000000,
                    "obtained_at_unix": 1899000000
                }
            }
        }"#;
        // Act
        let parsed: CredentialsFile = serde_json::from_str(json).unwrap();
        // Assert: backward-compat -- missing field deserializes as None.
        assert!(
            parsed.get("anthropic").unwrap().cloud_project_id.is_none(),
            "absent cloud_project_id must deserialize as None"
        );
    }

    #[test]
    fn cloud_project_id_none_is_omitted_from_json() {
        // Arrange: a record with cloud_project_id: None.
        let mut cf = CredentialsFile::empty();
        cf.upsert("anthropic", rec_at(1_900_000_000));
        // Act
        let json = serde_json::to_string(&cf).unwrap();
        // Assert: skip_serializing_if = "Option::is_none" must suppress the field.
        assert!(
            !json.contains("cloud_project_id"),
            "None cloud_project_id must be omitted from serialized JSON"
        );
    }
}

#[cfg(test)]
#[path = "types_debug_tests.rs"]
mod debug_tests;
