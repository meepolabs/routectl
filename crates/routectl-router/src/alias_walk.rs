//! The bounded walk over `[aliases]` chains: each entry in written order,
//! a literal alias key first (descending one level deeper), otherwise a
//! leaf the caller classifies. One depth bound for every walker; what a
//! walk does on reaching it is the caller's policy, so one caller can
//! fail the whole chain while another skips only the overflowing branch.
//! Pure over the table: the caller supplies the leaf lookup.

use std::collections::BTreeMap;

use crate::config::AliasValue;

/// The deepest alias nesting a walk descends into. A value reached at a
/// greater depth is not walked; the walk reports it through `on_overflow`.
pub const ALIAS_DEPTH_BOUND: usize = 8;

/// What one chain entry named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkedEntry {
    /// An `[aliases]` key, walked in place.
    Alias,
    /// Not an alias key; the leaf callback accepted it.
    Leaf,
    /// Neither; the entry is dropped.
    Unknown,
}

/// Walks every entry of `value` by [`walk_entry`], at nesting `depth` (0
/// for a top-level chain).
///
/// # Errors
/// Whatever `on_overflow` returns once `depth` exceeds
/// [`ALIAS_DEPTH_BOUND`]; an `Ok` from it skips this value and the walk
/// continues with the parent's next entry.
pub fn walk_value<E>(
    aliases: &BTreeMap<String, AliasValue>,
    value: &AliasValue,
    depth: usize,
    on_overflow: &mut impl FnMut() -> Result<(), E>,
    leaf: &mut impl FnMut(&str) -> bool,
) -> Result<(), E> {
    if depth > ALIAS_DEPTH_BOUND {
        return on_overflow();
    }
    for entry in value.nicknames() {
        walk_entry(aliases, entry, depth, on_overflow, leaf)?;
    }
    Ok(())
}

/// Walks one chain entry at nesting `depth`. A literal `[aliases]` key wins
/// over a leaf of the same name and is walked depth-first at `depth + 1`;
/// otherwise `leaf` decides whether the entry is a leaf. Wire-name glob and
/// `default` precedence do not apply inside a chain: a glob key is followed
/// only when an entry names its literal pattern.
///
/// # Errors
/// As [`walk_value`].
pub fn walk_entry<E>(
    aliases: &BTreeMap<String, AliasValue>,
    entry: &str,
    depth: usize,
    on_overflow: &mut impl FnMut() -> Result<(), E>,
    leaf: &mut impl FnMut(&str) -> bool,
) -> Result<WalkedEntry, E> {
    if let Some(nested) = aliases.get(entry) {
        walk_value(aliases, nested, depth + 1, on_overflow, leaf)?;
        return Ok(WalkedEntry::Alias);
    }
    Ok(if leaf(entry) {
        WalkedEntry::Leaf
    } else {
        WalkedEntry::Unknown
    })
}

#[cfg(test)]
#[path = "alias_walk_tests.rs"]
mod tests;
