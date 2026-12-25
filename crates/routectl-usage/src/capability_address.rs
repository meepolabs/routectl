//! Which address each provider entry's capability rows were learned at.
//!
//! A learned fact holds for the address it was learned at. The database keeps
//! one `meta` row per provider entry: a digest of the entry's address, and a
//! cutoff, the highest `capability_events` id when that address began. A row of
//! the entry counts only above the cutoff, and only while the entry still has
//! that address. The digest is the caller's; no address reaches this crate.
//!
//! A change reaches the writer through [`AddressBook`], state shared with the
//! handle, and not through the bounded queue, so a full queue cannot lose one.
//! The writer stores what is pending before it writes a later capability row.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};

use crate::handle::UsageHandle;

/// `meta` key prefix of the per-entry records; the entry name follows it.
const RECORD_KEY_PREFIX: &str = "capability_address:";

/// Separates a lane key's provider entry from its upstream model.
const LANE_SEPARATOR: char = '#';

/// One provider entry's stored address record.
#[derive(Clone, PartialEq, Eq)]
pub struct AddressRecord {
    digest: String,
    cutoff: i64,
}

impl AddressRecord {
    /// Whether the row `rowid` was learned at the address `digest` names.
    #[must_use]
    pub fn admits(&self, digest: &str, rowid: i64) -> bool {
        self.digest == digest && rowid > self.cutoff
    }

    /// A value this build cannot read admits no row and matches no address.
    fn parse(value: &str) -> Self {
        value
            .split_once(' ')
            .and_then(|(digest, cutoff)| {
                Some(Self {
                    digest: digest.to_string(),
                    cutoff: cutoff.parse().ok()?,
                })
            })
            .unwrap_or(Self {
                digest: String::new(),
                cutoff: i64::MAX,
            })
    }
}

/// Every stored address record, by provider entry name. A key without the
/// record prefix is skipped whatever its type; a record whose key or value is
/// not text fails the read.
pub fn read_address_records(
    conn: &Connection,
) -> Result<BTreeMap<String, AddressRecord>, rusqlite::Error> {
    // The prefix is matched and cut here because SQLite's text functions can
    // stop at a NUL, which an entry name may hold.
    let mut statement = conn.prepare("SELECT key, value FROM meta")?;
    let mut rows = statement.query([])?;
    let mut records = BTreeMap::new();
    while let Some(row) = rows.next()? {
        if !is_record_key(row.get_ref(0)?) {
            continue;
        }
        let key: String = row.get(0)?;
        if let Some(entry) = key.strip_prefix(RECORD_KEY_PREFIX) {
            let value: String = row.get(1)?;
            records.insert(entry.to_string(), AddressRecord::parse(&value));
        }
    }
    Ok(records)
}

fn is_record_key(key: ValueRef<'_>) -> bool {
    match key {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            bytes.starts_with(RECORD_KEY_PREFIX.as_bytes())
        }
        _ => false,
    }
}

/// The addresses handed over and not yet stored, and the rows each move
/// superseded.
#[derive(Default)]
pub struct AddressBook {
    entries: Mutex<BTreeMap<String, EntryAddress>>,
}

/// Reports no digest.
impl std::fmt::Debug for AddressBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressBook").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct EntryAddress {
    digest: String,
    /// Rows at or below this incarnation were learned before the entry moved.
    superseded_through: Option<u64>,
    /// Raised by every hand-over, so a store cannot settle a later one.
    revision: u64,
    pending: Option<Pending>,
}

/// What the writer still has to store for one entry.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// The entry has this address now. The stored record decides whether that
    /// is a move.
    Confirm,
    /// The entry moved, whatever the stored record says: it may have moved
    /// away and back since.
    Move,
}

/// One pending change as a store read it.
pub struct UnstoredAddress {
    entry: String,
    digest: String,
    revision: u64,
    pending: Pending,
}

impl AddressBook {
    fn locked(&self) -> MutexGuard<'_, BTreeMap<String, EntryAddress>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hand_over(&self, digests: BTreeMap<String, String>, moved_at: Option<u64>) {
        let mut entries = self.locked();
        for (name, digest) in digests {
            let entry = entries.entry(name).or_default();
            entry.digest = digest;
            entry.revision += 1;
            entry.superseded_through = entry.superseded_through.max(moved_at);
            if moved_at.is_some() {
                entry.pending = Some(Pending::Move);
            } else {
                entry.pending.get_or_insert(Pending::Confirm);
            }
        }
    }

    /// Whether a row on `lane_key` at `incarnation` was learned before its
    /// entry moved.
    pub fn supersedes(&self, lane_key: &str, incarnation: u64) -> bool {
        let Some((name, _)) = lane_key.split_once(LANE_SEPARATOR) else {
            return false;
        };
        self.locked()
            .get(name)
            .and_then(|entry| entry.superseded_through)
            .is_some_and(|through| incarnation <= through)
    }

    /// Every change not stored yet.
    pub fn unstored(&self) -> Vec<UnstoredAddress> {
        self.locked()
            .iter()
            .filter_map(|(name, entry)| {
                Some(UnstoredAddress {
                    entry: name.clone(),
                    digest: entry.digest.clone(),
                    revision: entry.revision,
                    pending: entry.pending?,
                })
            })
            .collect()
    }

    /// Settle `stored`, except where a later change arrived meanwhile.
    pub fn mark_stored(&self, stored: &[UnstoredAddress]) {
        let mut entries = self.locked();
        for change in stored {
            if let Some(entry) = entries.get_mut(&change.entry)
                && entry.revision == change.revision
            {
                entry.pending = None;
            }
        }
    }
}

/// Store `changes` in one transaction. A moved entry's cutoff is the highest
/// row id at that moment; an entry seen for the first time keeps every row.
pub fn store_addresses(
    conn: &Connection,
    changes: &[UnstoredAddress],
) -> Result<(), rusqlite::Error> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let newest_row: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id), 0) FROM capability_events",
        [],
        |r| r.get(0),
    )?;
    for change in changes {
        let key = format!("{RECORD_KEY_PREFIX}{}", change.entry);
        let held: Option<String> = tx
            .query_row("SELECT value FROM meta WHERE key = ?1", [&key], |r| {
                r.get(0)
            })
            .optional()?;
        let cutoff = match (change.pending, held) {
            (Pending::Confirm, None) => 0,
            (Pending::Confirm, Some(held))
                if AddressRecord::parse(&held).digest == change.digest =>
            {
                continue;
            }
            _ => newest_row,
        };
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, format!("{} {cutoff}", change.digest)],
        )?;
    }
    tx.commit()
}

impl UsageHandle {
    /// Tell the writer which address each provider entry has at a start, by
    /// digest. An entry whose stored record names another address has moved.
    /// Never blocks on the database.
    pub fn confirm_addresses(&self, digests: BTreeMap<String, String>) {
        self.hand_over_addresses(digests, None);
    }

    /// Tell the writer that each of these entries just got the address its
    /// digest names. A capability row of theirs at or below incarnation
    /// `superseded_through` is refused from here on. Never blocks on the
    /// database.
    pub fn begin_addresses(&self, digests: BTreeMap<String, String>, superseded_through: u64) {
        self.hand_over_addresses(digests, Some(superseded_through));
    }

    fn hand_over_addresses(&self, digests: BTreeMap<String, String>, moved_at: Option<u64>) {
        self.counters().addresses().hand_over(digests, moved_at);
        // Only a wake-up. When the queue is full, the writer looks at the book
        // before it handles the next message anyway.
        let _ = self
            .sender()
            .try_send(crate::writer::WriterMessage::addresses_changed());
    }
}

#[cfg(test)]
#[path = "capability_address_tests.rs"]
mod tests;
