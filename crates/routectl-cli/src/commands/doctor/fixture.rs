//! Test-only offline doctor report: the no-network sections run over a
//! context assembled from given state instead of a gather, so a fixture can
//! show a whole report without probing a credential store, reading the
//! environment or opening a config folder.

use std::time::Instant;

use routectl_auth::oauth::types::TokenRecord;
use routectl_auth::{LocalProbe, SecretRef};
use routectl_router::prices::PriceTable;
use routectl_router::{
    Config, DoctorReport, LearnedRegistryEntry, MatrixWarm, derive_effective_view,
};

use super::gather::{
    SecretCheck, SecretPresence, derive_knob_rows, derive_pricing_rows, oauth_presence,
    scheme_label,
};
use super::served::setting_of;
use super::{
    CapabilityInputs, CapabilityMatrixSource, DoctorContext, MatrixOrigin, NO_NETWORK_SECTIONS,
    build_report_over,
};

/// What an offline report is built from.
pub struct OfflineInputs {
    pub config: Config,
    pub raw_config: String,
    /// Each OAuth provider id with what its local probe found.
    pub probes: Vec<(&'static str, LocalProbe)>,
    /// Each stored seat key, and whether its token is still usable.
    pub seats: Vec<(String, bool)>,
    /// The `[providers]` entries whose own secret reference does not resolve.
    pub unresolved: Vec<&'static str>,
    /// The managed secret files no provider references.
    pub orphan_secrets: Vec<String>,
    /// The resident learned entries, read at `now`.
    pub learned: Vec<LearnedRegistryEntry>,
    pub now: (Instant, i64),
    /// The table in the shipped table's place.
    pub prices: PriceTable,
}

/// The no-network report over `inputs`, priced against their own table, with
/// the config's version as a running daemon accepted it.
pub fn offline_report(inputs: OfflineInputs) -> DoctorReport {
    let (now, now_ms) = inputs.now;
    let matrix = CapabilityMatrixSource::Available {
        refusal_answers: routectl_router::LearnedRefusalAnswers::at_start(
            &inputs.config,
            &inputs.learned,
            now,
        ),
        entries: inputs.learned,
        now,
        now_ms,
        replay: None,
        seed_clears: Vec::new(),
    };
    let view = derive_effective_view(&inputs.config, None, Some(&inputs.prices));
    let seats: Vec<(String, TokenRecord)> = inputs
        .seats
        .into_iter()
        .map(|(key, usable)| (key, token(usable, now_ms)))
        .collect();
    let now_unix = unix_secs(now_ms);
    let ctx = DoctorContext {
        raw_config: Some(inputs.raw_config),
        config_load_error: None,
        accepted_config_version: Some(routectl_router::CURRENT_CONFIG_VERSION),
        secret_checks: secret_checks(&inputs.config, &seats, now_unix, &inputs.unresolved),
        probes: inputs.probes,
        seats,
        auth_store_error: None,
        orphan_secrets: inputs.orphan_secrets,
        orphan_seats: Vec::new(),
        probe_results: Vec::new(),
        now_unix,
        login_config: None,
        binary_version: env!("CARGO_PKG_VERSION"),
        capability: CapabilityInputs {
            panel_unavailable: None,
        },
        pricing: derive_pricing_rows(&inputs.config, &view),
        knobs: derive_knob_rows(&inputs.config, &view, &matrix),
        tuning: view.tuning,
        capability_matrix: matrix,
        matrix_origin: MatrixOrigin::Resident(MatrixWarm {
            outcome: "replayed".to_string(),
            class: None,
            summary: None,
        }),
        beta_seed: routectl_router::BetaSeedScope::EMPTY,
        reload_failure: None,
        parked_seats: Vec::new(),
        unusable_seats: Vec::new(),
        leftover_catalog_files: Vec::new(),
        legacy_folders: Vec::new(),
        config: inputs.config,
    };
    build_report_over(&ctx, NO_NETWORK_SECTIONS)
}

/// One check per provider secret reference: an `oauth://` ref by its own
/// seat in `seats` at `now` (the rule the real gather applies), any other
/// ref resolving unless its entry is listed in `unresolved`.
fn secret_checks(
    config: &Config,
    seats: &[(String, TokenRecord)],
    now: u64,
    unresolved: &[&str],
) -> Vec<SecretCheck> {
    let mut out = Vec::new();
    for (name, entry) in &config.providers {
        for uri in entry.secret_uris() {
            let oauth = match SecretRef::parse(uri) {
                Ok(SecretRef::OAuth { provider, label }) => Some((provider, label)),
                _ => None,
            };
            let presence = match &oauth {
                Some((provider, label)) => {
                    oauth_presence(provider, label.as_deref(), Some(seats), now)
                }
                None if unresolved.contains(&name.as_str()) => SecretPresence::Missing,
                None => SecretPresence::Present,
            };
            let (oauth_id, oauth_label) = oauth.unzip();
            out.push(SecretCheck {
                provider: name.clone(),
                setting: setting_of(entry, uri),
                scheme: scheme_label(uri),
                presence,
                oauth_id,
                oauth_label: oauth_label.flatten(),
            });
        }
    }
    out
}

/// A stored token: a usable one carries a refresh token, an unusable one
/// expired an hour before `now_ms` with none.
fn token(usable: bool, now_ms: i64) -> TokenRecord {
    let json = serde_json::json!({
        "access_token": "fixture-access",
        "refresh_token": if usable { "fixture-refresh" } else { "" },
        "token_type": "Bearer",
        "expires_at_unix": unix_secs(now_ms).saturating_sub(3_600),
        "scopes": ["user:inference"],
        "account": { "email": null, "account_id": null },
        "obtained_at_unix": 0,
    });
    serde_json::from_value(json).expect("a valid token record")
}

fn unix_secs(now_ms: i64) -> u64 {
    u64::try_from(now_ms / 1000).expect("the fixture instant is after the epoch")
}
