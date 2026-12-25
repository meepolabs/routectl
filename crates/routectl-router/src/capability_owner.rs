//! Whether a learned capability fact still belongs to the provider entry its
//! lane names.
//!
//! A lane (`provider_entry#upstream`) names a `[providers]` entry by its
//! operator-chosen name, and a name is not an identity: an operator can delete
//! the entry, or keep the name and change its `kind`. Either way the facts
//! learned under the old entry describe an endpoint the current config no
//! longer egresses to, so they must not act on whatever the name now points
//! at. The owner of a fact is therefore the pair (entry name, entry kind),
//! and this module is the one place that compares a fact's recorded owner
//! against the current config. Boot replay and hot-reload carry-over both
//! call it, so a fact a reload drops is also a fact the next restart skips.
//! The resident registry keys each fact by the kind that wrote it, so a
//! request still holding the outgoing Router reads and writes only its own
//! kind's version and never acts on, or removes, the current kind's facts.
//!
//! An entry that keeps its name and kind but gets another address owns none of
//! the facts learned at the old one either. [`owner_decision`] cannot see that,
//! because a fact does not record an address; [`address_digests`] is what a
//! reload and the ledger read compare instead. A reload drops the entry's facts
//! from memory, and the usage database keeps, per entry, the digest and the
//! last row of the previous address, so a restart skips the same facts.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use crate::config::{ProviderEntry, normalized_base_url};
use crate::state_key::StateKey;

/// The owner check's verdict for one learned fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerDecision {
    /// The lane's provider entry exists and still has the recorded kind.
    Owned,
    /// The lane's provider entry is absent from the current config.
    EntryRemoved,
    /// The lane's provider entry exists under a different kind.
    KindChanged,
    /// The fact carries no provider kind, so ownership cannot be shown.
    /// Treated as unowned: replaying it would attach a fact of unknown origin
    /// to whatever the entry is now.
    KindUnrecorded,
}

impl OwnerDecision {
    /// Stable log token for a skip; `None` for [`Self::Owned`].
    pub const fn skip_reason(self) -> Option<&'static str> {
        match self {
            Self::Owned => None,
            Self::EntryRemoved => Some("owner_entry_removed"),
            Self::KindChanged => Some("owner_kind_changed"),
            Self::KindUnrecorded => Some("owner_kind_unrecorded"),
        }
    }
}

/// Decide whether a fact on `lane`, recorded under `recorded_kind`, belongs
/// to the entry `providers` configures under that name today.
pub fn owner_decision(
    lane: &StateKey,
    recorded_kind: &str,
    providers: &BTreeMap<String, ProviderEntry>,
) -> OwnerDecision {
    let Some(entry) = providers.get(lane.provider_entry()) else {
        return OwnerDecision::EntryRemoved;
    };
    recorded_kind_decision(recorded_kind, entry.kind_str())
}

/// [`owner_decision`] once the lane's provider entry is known to configure
/// `current_kind`: only the kind comparison remains. A configured entry's kind
/// is never empty, so for [`owner_decision`] an empty recorded kind is always
/// unowned; a `current_kind` that is itself empty matches only an entry written
/// with none.
pub fn recorded_kind_decision(recorded_kind: &str, current_kind: &str) -> OwnerDecision {
    if recorded_kind == current_kind {
        return OwnerDecision::Owned;
    }
    if recorded_kind.is_empty() {
        return OwnerDecision::KindUnrecorded;
    }
    OwnerDecision::KindChanged
}

/// Hashed ahead of the address. A digest is stored, so a change to what is
/// hashed changes the version here, and every entry then counts as moved once.
const ADDRESS_DIGEST_PREFIX: &str = "routectl provider address v1\n";

/// A digest of the address `entry` sends to, the same for two spellings of one
/// address. Kind and credential are not part of it. The address itself never
/// leaves this function: a `base_url` can carry a secret in its path.
fn address_digest(entry: &ProviderEntry) -> String {
    let address = match (entry.classifiable_egress_base_url(), &entry.cloud) {
        (Some(base), _) => normalized_base_url(&base),
        (None, Some(cloud)) => format!("aws:{}", cloud.aws_region()),
        (None, None) => String::new(),
    };
    let digest = Sha256::new()
        .chain_update(ADDRESS_DIGEST_PREFIX)
        .chain_update(address)
        .finalize();
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The address digest of every provider entry, by name. For comparison and for
/// the usage database only; it is never shown or logged.
pub fn address_digests(providers: &BTreeMap<String, ProviderEntry>) -> BTreeMap<String, String> {
    providers
        .iter()
        .map(|(name, entry)| (name.clone(), address_digest(entry)))
        .collect()
}

/// The entries of `next` whose address begins with it, with their digests:
/// `previous` had the entry at another address, or not at all.
pub fn moved_addresses(
    previous: &BTreeMap<String, ProviderEntry>,
    next: &BTreeMap<String, ProviderEntry>,
) -> BTreeMap<String, String> {
    let before = address_digests(previous);
    let mut after = address_digests(next);
    after.retain(|name, digest| before.get(name) != Some(digest));
    after
}

#[cfg(test)]
#[path = "capability_owner_tests.rs"]
mod tests;
