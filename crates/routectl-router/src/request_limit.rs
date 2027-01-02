//! How a model's request limit treated the requests of the last five
//! minutes: how many it held back so that nothing was sent to any provider,
//! and how many it let through. Observation only: no admission reads it.

use std::time::Instant;

const MINUTES: usize = 5;
const SECS_PER_MINUTE: u64 = 60;

#[derive(Debug, Clone, Copy, Default)]
struct Minute {
    /// Whole minutes from the anchor to this one.
    index: u64,
    held: u32,
    let_through: u32,
}

/// One model's counts, a cell per minute, the current one included. A cell
/// is reused five minutes later, and a read passes over one that is too old,
/// so the counts run out without traffic.
#[derive(Debug)]
pub struct LimitCounts {
    anchor: Instant,
    minutes: [Minute; MINUTES],
}

/// The counts of the last five minutes together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LimitTotals {
    pub held: u32,
    pub let_through: u32,
    pub minutes_held: u32,
}

impl LimitCounts {
    pub fn starting_at(anchor: Instant) -> Self {
        Self {
            anchor,
            minutes: [Minute::default(); MINUTES],
        }
    }

    pub fn count_held(&mut self, now: Instant) {
        let minute = self.minute_at(now);
        minute.held = minute.held.saturating_add(1);
    }

    pub fn count_let_through(&mut self, now: Instant) {
        let minute = self.minute_at(now);
        minute.let_through = minute.let_through.saturating_add(1);
    }

    pub fn clear(&mut self) {
        self.minutes = [Minute::default(); MINUTES];
    }

    pub fn totals(&self, now: Instant) -> LimitTotals {
        let current = self.index_of(now);
        self.minutes
            .iter()
            .filter(|minute| minute.index + MINUTES as u64 > current)
            .fold(LimitTotals::default(), |sum, minute| LimitTotals {
                held: sum.held.saturating_add(minute.held),
                let_through: sum.let_through.saturating_add(minute.let_through),
                minutes_held: sum.minutes_held + u32::from(minute.held > 0),
            })
    }

    fn index_of(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.anchor).as_secs() / SECS_PER_MINUTE
    }

    fn minute_at(&mut self, now: Instant) -> &mut Minute {
        let index = self.index_of(now);
        let cell = &mut self.minutes[(index % MINUTES as u64) as usize];
        if cell.index != index {
            *cell = Minute {
                index,
                ..Minute::default()
            };
        }
        cell
    }
}

/// Where the config sets the request limit a model runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestLimitPlace {
    /// The `[providers]` entry of this name.
    ProviderEntry(String),
    /// The `[pools]` block of this name.
    Pool(String),
    /// More than one of them: the model's accounts take their limits from
    /// different places.
    Several,
}

/// How one model's request limit treated the requests of the last five
/// minutes. A request counts once per model, whichever accounts it tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestLimitStatus {
    /// The `[models]` key.
    pub model: String,
    /// Where the limit is set.
    pub place: RequestLimitPlace,
    /// Requests the limit held back that ended with nothing sent to any
    /// provider.
    pub held: u32,
    /// Requests at least one account of the model admitted.
    pub let_through: u32,
    /// In how many of the minutes a request was held.
    pub minutes_held: u32,
}

#[cfg(test)]
#[path = "request_limit_tests.rs"]
mod tests;
