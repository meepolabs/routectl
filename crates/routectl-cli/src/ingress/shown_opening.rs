//! The in-flight attempt's first-event opening usage a stream's early frame
//! shows, tied to the slot that later says whether that attempt served.

use routectl_core::OpeningUsage;
use routectl_router::AttemptOpening;

/// An opening usage read from a router [`AttemptOpening`] slot before the
/// dispatch committed, with the id of the attempt that carried it.
///
/// Whether that attempt went on to serve is read from the slot when asked
/// ([`Self::served`]), by attempt identity, never by comparing values.
#[derive(Debug, Clone)]
pub struct ShownOpening {
    usage: OpeningUsage,
    attempt: u32,
    slot: AttemptOpening,
}

impl ShownOpening {
    /// The opening `usage` attempt `attempt` carried, read from `slot`.
    pub const fn new(usage: OpeningUsage, attempt: u32, slot: AttemptOpening) -> Self {
        Self {
            usage,
            attempt,
            slot,
        }
    }

    /// The slot's current value, if the in-flight attempt carried an
    /// opening usage.
    pub fn snapshot(slot: &AttemptOpening) -> Option<Self> {
        slot.read()
            .map(|(attempt, usage)| Self::new(usage, attempt, slot.clone()))
    }

    /// The opening usage shown.
    pub const fn usage(&self) -> &OpeningUsage {
        &self.usage
    }

    /// True once the attempt that carried this opening is the one that
    /// committed.
    pub fn served(&self) -> bool {
        self.slot.served() == Some(self.attempt)
    }
}

#[cfg(test)]
#[path = "shown_opening_tests.rs"]
mod tests;
