//! The models the running daemon has learned one account may not use, read
//! over the wire for `routectl doctor`.
//!
//! The daemon keeps these in memory only, so the ledger replay behind the
//! capability matrix never holds one. One `GET /status/health` goes through
//! the same client, caps and failure reasons as the needs-attention read
//! ([`daemon_attention`]).
//!
//! Only the learned rows under the model-access key are kept, and of each only
//! the lane, action, age and expiry. A field that is missing or of another
//! type reads as absent; nothing in a row can fail the read. A daemon that
//! predates the key serves no such row.

use routectl_core::capability::MODEL_ACCESS;
use routectl_router::Config;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::daemon_attention::{
    self, MAX_ITEMS, MAX_SUBJECT_CHARS, MAX_TOKEN_CHARS, Reason, Unavailable, safe,
};
use crate::handlers::status::{HEALTH_SCHEMA_VERSION, utc_rfc3339};

pub const HEALTH_PATH: &str = "/status/health";

const MS_PER_MINUTE: i64 = 60_000;
const MS_PER_HOUR: i64 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;

/// The list a daemon served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonModelAccess {
    /// The URL dialed.
    pub address: String,
    pub schema_version: u64,
    /// The envelope's `as_of`, as received.
    pub as_of: Option<String>,
    pub list: RestrictionList,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RestrictionList {
    pub restrictions: Vec<Restriction>,
}

/// One account and model the daemon tries last, as received.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restriction {
    /// The learned lane, `provider_entry#upstream`.
    pub lane: Option<String>,
    pub action: Option<String>,
    pub age_ms: Option<i64>,
    pub expires_at_ms: Option<i64>,
}

impl Restriction {
    fn of(row: &Value) -> Option<Self> {
        let text = |field: &str| row.get(field)?.as_str().map(str::to_string);
        let number = |field: &str| row.get(field)?.as_i64();
        (row.get("capability_key")?.as_str()? == MODEL_ACCESS).then(|| Self {
            lane: text("state_key"),
            action: text("action"),
            age_ms: number("age_ms"),
            expires_at_ms: number("expires_at_ms"),
        })
    }
}

#[derive(Deserialize)]
struct Envelope {
    schema_version: u64,
    #[serde(default)]
    as_of: Option<String>,
    #[serde(default)]
    data: Option<Value>,
    #[serde(default)]
    unavailable: Option<String>,
}

/// Read the configured daemon's list, `timeout` bounding the round trip.
pub async fn fetch_within(
    config: &Config,
    timeout: std::time::Duration,
) -> Result<DaemonModelAccess, Unavailable> {
    let (address, body) = daemon_attention::read_route(config, HEALTH_PATH, timeout).await?;
    parse(&address, &body).map_err(|failure| Unavailable {
        address: Some(address.clone()),
        ..failure
    })
}

/// A schema newer than this build may give a field another meaning, so it is
/// refused; an older one only lacks fields.
fn parse(address: &str, body: &[u8]) -> Result<DaemonModelAccess, Unavailable> {
    let unrecognized = || Unavailable::new(Reason::Unrecognized, None);
    let envelope: Envelope = serde_json::from_slice(body).map_err(|_| unrecognized())?;
    if envelope.schema_version > u64::from(HEALTH_SCHEMA_VERSION) {
        return Err(unrecognized());
    }
    if let Some(code) = envelope.unavailable {
        return Err(Unavailable {
            daemon_code: Some(safe(&code, daemon_attention::MAX_DAEMON_CODE_CHARS)),
            ..unrecognized()
        });
    }
    let data = envelope.data.ok_or_else(unrecognized)?;
    let restrictions: Vec<Restriction> = data
        .get("learned_negatives")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Restriction::of)
        .collect();
    if restrictions.len() > MAX_ITEMS {
        return Err(unrecognized());
    }
    Ok(DaemonModelAccess {
        address: address.to_string(),
        schema_version: envelope.schema_version,
        as_of: envelope.as_of,
        list: RestrictionList { restrictions },
    })
}

/// The block's title line.
fn title() -> String {
    format!("[{}]", routectl_router::capability_label(MODEL_ACCESS))
}

/// The block's lines: one per restriction, or none at all when the daemon
/// holds none.
pub fn render(served: &DaemonModelAccess) -> Vec<String> {
    let restrictions = &served.list.restrictions;
    if restrictions.is_empty() {
        return Vec::new();
    }
    std::iter::once(title())
        .chain(restrictions.iter().map(render_restriction))
        .collect()
}

fn render_restriction(restriction: &Restriction) -> String {
    let text = |value: &Option<String>, cap| {
        value
            .as_deref()
            .map_or_else(|| "unknown".to_string(), |raw| safe(raw, cap))
    };
    format!(
        "  {}: {}, learned {}, expires {}",
        text(&restriction.lane, MAX_SUBJECT_CHARS),
        text(&restriction.action, MAX_TOKEN_CHARS),
        restriction
            .age_ms
            .map_or_else(|| "at an unknown time".to_string(), age_text),
        restriction
            .expires_at_ms
            .map_or_else(|| "at an unknown time".to_string(), utc_rfc3339),
    )
}

fn age_text(age_ms: i64) -> String {
    let (count, unit) = match age_ms.max(0) {
        ms if ms < MS_PER_MINUTE => return "under 1 min ago".to_string(),
        ms if ms < MS_PER_HOUR => (ms / MS_PER_MINUTE, "min"),
        ms if ms < MS_PER_DAY => (ms / MS_PER_HOUR, "h"),
        ms => (ms / MS_PER_DAY, "d"),
    };
    format!("{count} {unit} ago")
}

/// The one line shown when the list could not be read. The needs-attention
/// block already explains a reason both reads share, so it is not repeated.
pub fn render_unavailable(failure: &Unavailable, attention: Option<&Unavailable>) -> String {
    if attention.is_some_and(|other| other.reason == failure.reason) {
        return format!("{} unavailable, for the same reason", title());
    }
    format!("{} unavailable ({})", title(), failure.reason.as_str())
}

#[cfg(test)]
#[path = "daemon_model_access_tests.rs"]
mod tests;
