//! The problems and known limits seen since the daemon started, for the
//! status surface.
//!
//! Owned by `AppState`, which outlives router hot-swaps, so a config reload
//! keeps the list. In memory only: a restart starts over.
//!
//! Content-free by type: a [`Sighting`] holds words of routectl's source,
//! numbers, masked paths and a [`RequestOutline`]. Nothing here accepts bytes,
//! a JSON value, a request or a string made at run time.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use routectl_core::wire_check::{IngressDialect, Leg, PathClass, RequestOutline, WirePattern};
use routectl_usage::Harness;

/// Most rows kept, both groups together.
pub const MAX_ROWS: usize = 64;

/// What was seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProblemKind {
    /// The request ended in an error of routectl's own.
    InternalError,
    /// Routectl could not read a reply, whatever the request then ended in.
    ReplyUnreadable,
    /// Routectl could not write a good reply in the client's format.
    ReplyNotRendered,
    /// The wire check found a difference no edit declares.
    UnexplainedChange {
        /// The direction of the compared body.
        leg: Leg,
        /// How the bodies differ.
        class: PathClass,
    },
    /// The provider's format has no place for something the client sent.
    KnownLimit {
        /// The provider format that lost it.
        lane: &'static str,
        /// What was lost.
        class: &'static str,
    },
}

impl ProblemKind {
    /// Whether the kind belongs to the known limits rather than the problems.
    pub const fn is_known_limit(self) -> bool {
        matches!(self, Self::KnownLimit { .. })
    }

    /// The closed token the panel shows.
    pub fn token(self) -> String {
        match self {
            Self::InternalError => "internal_error".to_owned(),
            Self::ReplyUnreadable => "reply_unreadable".to_owned(),
            Self::ReplyNotRendered => "reply_not_rendered".to_owned(),
            Self::UnexplainedChange { leg, class } => {
                format!("unexplained_change/{}/{}", leg.label(), class.label())
            }
            Self::KnownLimit { lane, class } => format!("{lane}/{class}"),
        }
    }
}

/// What makes two sightings one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowKey {
    /// What was seen.
    pub kind: ProblemKind,
    /// The provider format it was seen in; none when no provider was called.
    pub provider_format: Option<&'static str>,
    /// The client's format.
    pub client_format: IngressDialect,
    /// Whether the client asked for a stream.
    pub streamed: bool,
}

/// The model a request was handed to, as far as it may be named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelNote {
    /// An id the shipped price table lists, in the table's own bytes.
    Listed(&'static str),
    /// Any other id.
    Custom,
    /// The request was handed to targets of more than one model, so no one
    /// model is meant. A target that was only skipped does not count.
    FellBack,
    /// The request was handed to no provider.
    Unknown,
}

/// Longest [`HarnessVersion`], in bytes.
const MAX_VERSION_LEN: usize = 20;

/// Longest group of digits in a [`HarnessVersion`].
const MAX_VERSION_GROUP_LEN: usize = 8;

/// A client version: two to four groups of digits with a dot between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessVersion {
    bytes: [u8; MAX_VERSION_LEN],
    len: usize,
}

impl HarnessVersion {
    /// The version in `token`, a version or a `product/version` pair; none
    /// for any other form.
    pub fn parse(token: &str) -> Option<Self> {
        let version = token.split_once('/').map_or(token, |(_, version)| version);
        let is_plain = (2..=4).contains(&version.split('.').count())
            && version.split('.').all(|group| {
                (1..=MAX_VERSION_GROUP_LEN).contains(&group.len())
                    && group.bytes().all(|b| b.is_ascii_digit())
            });
        let mut bytes = [0; MAX_VERSION_LEN];
        bytes
            .get_mut(..version.len())
            .filter(|_| is_plain)?
            .copy_from_slice(version.as_bytes());
        Some(Self {
            bytes,
            len: version.len(),
        })
    }

    /// The version as text.
    pub fn as_str(&self) -> &str {
        self.bytes
            .get(..self.len)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .unwrap_or_default()
    }
}

/// Why a sighting has no outline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoOutline {
    /// The body is larger than an outline is made of.
    TooLarge,
    /// The body is nested too deep, holds too many values or does not parse.
    NotOutlined,
}

impl NoOutline {
    /// The closed token the panel shows.
    pub const fn token(self) -> &'static str {
        match self {
            Self::TooLarge => "body_too_large",
            Self::NotOutlined => "not_outlined",
        }
    }
}

/// When a request ended, once to compare and once to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// Orders two requests.
    pub at: Instant,
    /// Epoch milliseconds.
    pub epoch_ms: i64,
}

/// One request with something to list.
#[derive(Debug, Clone)]
pub struct Sighting {
    /// When it ended.
    pub ended: Ended,
    /// The client's format.
    pub client_format: IngressDialect,
    /// Whether the client asked for a stream.
    pub streamed: bool,
    /// What was seen, each kind and provider format once.
    pub found: Vec<Found>,
    /// The model it was handed to.
    pub model: ModelNote,
    /// The client program.
    pub harness: Harness,
    /// Its version, for a known program.
    pub version: Option<HarnessVersion>,
    /// The outline of its body.
    pub outline: Result<Arc<RequestOutline>, NoOutline>,
}

/// One thing a request is listed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// What it is.
    pub kind: ProblemKind,
    /// The provider format it was seen in.
    pub provider_format: Option<&'static str>,
    /// How often the request showed it: the replies for
    /// [`ProblemKind::ReplyUnreadable`], and 1 for any other kind.
    pub count: u64,
    /// Masked places of an unexplained change; empty for any other kind.
    pub paths: Vec<WirePattern>,
}

/// One row: a key, how often it was seen, and what the newest request that
/// showed it was.
#[derive(Debug, Clone)]
pub struct Row {
    /// What the row counts.
    pub key: RowKey,
    /// The replies for [`ProblemKind::ReplyUnreadable`], of which one request
    /// can have several, and the requests that showed any other kind.
    pub count: u64,
    /// When the first request that showed it ended, epoch milliseconds.
    pub first_seen_ms: i64,
    /// When the last such request ended.
    pub last: Ended,
    /// Of the last one.
    pub model: ModelNote,
    /// Of the last one.
    pub harness: Harness,
    /// Of the last one.
    pub version: Option<HarnessVersion>,
    /// Of the last one.
    pub paths: Vec<WirePattern>,
    /// Why the last one has no outline, if it has none.
    pub no_outline: Option<NoOutline>,
    /// The newest outline, and when its request ended.
    pub outline: Option<(Arc<RequestOutline>, Ended)>,
}

/// Everything the panel shows, read at one moment.
#[derive(Debug, Clone)]
pub struct ProblemSnapshot {
    /// When the daemon started, epoch milliseconds.
    pub started_ms: i64,
    /// Every row, in no order.
    pub rows: Vec<Row>,
    /// Rows given up for others since the start.
    pub kinds_dropped: u64,
    /// Bodies that could not be outlined since the start.
    pub outline_failures: u64,
}

/// The rows seen since the daemon started.
#[derive(Debug)]
pub struct ProblemStore {
    started_ms: i64,
    state: Mutex<State>,
    #[cfg(test)]
    pub(crate) outline_hook: OutlineHook,
}

#[derive(Debug, Default)]
struct State {
    rows: HashMap<RowKey, Row>,
    kinds_dropped: u64,
    outline_failures: u64,
}

impl Default for ProblemStore {
    fn default() -> Self {
        Self {
            started_ms: crate::local_time::unix_ms(time::OffsetDateTime::now_utc()),
            state: Mutex::default(),
            #[cfg(test)]
            outline_hook: OutlineHook::default(),
        }
    }
}

impl ProblemStore {
    /// Count `sighting` in the row of each thing it found. The request that
    /// ended last decides what a row says, whichever call comes first.
    pub(crate) fn note_ended(&self, sighting: Sighting) {
        let mut state = self.state.lock();
        if matches!(sighting.outline, Err(NoOutline::NotOutlined)) {
            state.outline_failures = state.outline_failures.saturating_add(1);
        }
        let Sighting {
            ended,
            client_format,
            streamed,
            found,
            model,
            harness,
            version,
            outline,
        } = sighting;
        for Found {
            kind,
            provider_format,
            count,
            paths,
        } in found
        {
            let key = RowKey {
                kind,
                provider_format,
                client_format,
                streamed,
            };
            state.add(Row {
                key,
                count,
                first_seen_ms: ended.epoch_ms,
                last: ended,
                model,
                harness,
                version,
                paths,
                no_outline: outline.as_ref().err().copied(),
                outline: outline.as_ref().ok().map(|text| (Arc::clone(text), ended)),
            });
        }
    }

    /// A copy of every row and counter.
    pub fn snapshot(&self) -> ProblemSnapshot {
        let state = self.state.lock();
        ProblemSnapshot {
            started_ms: self.started_ms,
            rows: state.rows.values().cloned().collect(),
            kinds_dropped: state.kinds_dropped,
            outline_failures: state.outline_failures,
        }
    }
}

impl State {
    fn add(&mut self, seen: Row) {
        if let Some(row) = self.rows.get_mut(&seen.key) {
            row.merge(seen);
        } else if self.make_room(seen.key.kind) {
            self.rows.insert(seen.key, seen);
        }
    }

    /// Whether a new row of `kind` has a place. When every place is taken the
    /// known limit seen longest ago gives up its own, and a problem only to
    /// another problem when no known limit is left.
    fn make_room(&mut self, kind: ProblemKind) -> bool {
        if self.rows.len() < MAX_ROWS {
            return true;
        }
        self.kinds_dropped = self.kinds_dropped.saturating_add(1);
        let oldest = |known_limit: bool| {
            self.rows
                .values()
                .filter(|row| row.key.kind.is_known_limit() == known_limit)
                .min_by_key(|row| row.last.at)
                .map(|row| row.key)
        };
        let victim =
            oldest(true).or_else(|| (!kind.is_known_limit()).then(|| oldest(false)).flatten());
        victim.is_some_and(|key| self.rows.remove(&key).is_some())
    }
}

impl Row {
    /// Add the count of `seen`, one more request with the same key. What it
    /// counts depends on the kind: see [`Row::count`].
    fn merge(&mut self, seen: Self) {
        self.count = self.count.saturating_add(seen.count);
        self.first_seen_ms = self.first_seen_ms.min(seen.first_seen_ms);
        let is_newer_outline = match (&self.outline, &seen.outline) {
            (Some((_, held)), Some((_, new))) => new.at >= held.at,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        if is_newer_outline {
            self.outline = seen.outline;
        }
        if seen.last.at >= self.last.at {
            self.last = seen.last;
            self.model = seen.model;
            self.harness = seen.harness;
            self.version = seen.version;
            self.paths = seen.paths;
            self.no_outline = seen.no_outline;
        }
    }
}

/// Runs just before a request of this store is outlined, on its thread.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct OutlineHook(Mutex<Option<Box<dyn FnMut() + Send>>>);

#[cfg(test)]
impl OutlineHook {
    pub(crate) fn set(&self, hook: impl FnMut() + Send + 'static) {
        *self.0.lock() = Some(Box::new(hook));
    }

    pub(crate) fn run(&self) {
        if let Some(hook) = self.0.lock().as_mut() {
            hook();
        }
    }
}

#[cfg(test)]
impl std::fmt::Debug for OutlineHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OutlineHook")
    }
}

#[cfg(test)]
#[path = "problems_tests.rs"]
mod tests;
