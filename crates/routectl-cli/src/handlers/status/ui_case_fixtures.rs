//! Test-only review cases for the Now and Accounts views: each case is a
//! small config, a seeded ledger and the daemon state a reviewer needs to
//! see, served as the `/status` aggregate and the QUERY answers. Every payload is built by the panels' own builders
//! (`build_from_sources`, the attention list through its recovery memory,
//! the query reads over the seeded ledger), never written as JSON.
//!
//! A case is built at an explicit instant, so the browser tests read it at
//! the fixture instant and the review server at the wall clock. Nothing here
//! reads a config folder, a credentials store or the network: the config is
//! parsed from text and the ledger lives in a temp dir.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use routectl_core::EligibilityReason;
use routectl_core::failure_class::LastOutcome;
use routectl_router::router::RouteTargetStatus;
use routectl_router::runtime_state::{
    CircuitPhase, CredentialUnusableStatus, ProviderGateStatus, UnusableCause,
};
use routectl_router::{
    AccountIdentities, AccountReading, AccountReadings, AccountWindow, Billing, Config, Finding,
    LastReading, LengthClass, PlacementBirths, PlacementMoves, PlacementStatus, PoolEligibility,
    PoolPlacement, ReadingSource, ReadingWindow, RejectionTotals, ReportState, STALE_AFTER,
    SeatPlacement, Started, StateKey, UsageVendor,
};
use serde_json::Value;

use super::accounts::{AccountSources, build_from_sources};
use super::attention::{AttentionSources, DriverReads};
use super::router_view::AccountCredential;
use super::usage_health::{AccountReadingHistory, LedgerHealth};
use super::{AggregatePanels, Panel, StatusAggregate, utc_rfc3339};
use crate::commands::doctor::SeatFix;
use crate::commands::pricing::is_subscription;
use crate::server::seat_driver::{SeatDriverHealthSnapshot, managed_seats};
use crate::server::usage_poll::{PollStateSnapshot, SeatPollSnapshot};

const MIN_MS: i64 = 60_000;
const UPSTREAM: &str = "claude-sonnet-4-5";
const SEAT_MODEL: &str = "sonnet";
const FIVE_HOURS: u64 = 18_000;
const SEVEN_DAYS: u64 = 604_800;

/// One review case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCase {
    /// An empty ledger and no subscription login: API-key and cloud entries.
    Empty,
    /// One subscription seat, alone in its pool, with readings and traffic.
    OneSeat,
    /// A five-seat pool, two seats carrying traffic and three idle, each
    /// ranked as its reading stands.
    FiveSeatPool,
    /// A six-seat pool the pace rule ranks on pace alone, two seats tied
    /// first; one seat, with a long name, also reports a seven-day window
    /// the others lack, and three more carry long names of other shapes.
    PacedPool,
    /// A two-seat pool with one seat logged out.
    LoggedOut,
    /// The logged-out pool beside the API-key and cloud entries, one API-key
    /// entry's credential unreadable: a login to run beside a correction in
    /// words. A third seat, logged out too, has a label with two spaces in
    /// a row.
    KeyUnusable,
    /// A three-seat pool, two seats logged out: one on an entry that ends in
    /// its login label, one on an entry that ends in another word.
    NamedSeats,
    /// One seat whose usage poll has failed for 15 minutes.
    PollFailing,
    /// Three models on one passthrough entry, each its own upstream, all
    /// open after a server error; a model on another entry that carried
    /// traffic; and a two-seat pool nothing was sent to.
    PassthroughHop,
    /// Every view at a daily operator's density: a five-seat pool in mixed
    /// states beside a passthrough-style twin, a one-seat pool and eight
    /// more entries, 31 models in total, a lane changed in transit on a dozen paths, learned
    /// capabilities in every verdict, a whole doctor report and a day of
    /// mixed traffic.
    Dense,
}

impl UiCase {
    pub const ALL: [Self; 10] = [
        Self::Empty,
        Self::OneSeat,
        Self::FiveSeatPool,
        Self::PacedPool,
        Self::LoggedOut,
        Self::KeyUnusable,
        Self::NamedSeats,
        Self::PollFailing,
        Self::PassthroughHop,
        Self::Dense,
    ];

    /// The case's name on the review server's command line.
    pub const fn token(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::OneSeat => "one-seat",
            Self::FiveSeatPool => "five-seat-pool",
            Self::PacedPool => "paced-pool",
            Self::LoggedOut => "logged-out",
            Self::KeyUnusable => "key-unusable",
            Self::NamedSeats => "named-seats",
            Self::PollFailing => "poll-failing",
            Self::PassthroughHop => "passthrough-hop",
            Self::Dense => "dense",
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|case| case.token() == token)
    }

    fn layout(self) -> Layout {
        match self {
            Self::Empty => Layout {
                pool: None,
                seats: Vec::new(),
                keyed_entries: true,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::OneSeat => Layout {
                pool: Some("main"),
                seats: vec![SeatSpec {
                    windows: vec![(FIVE_HOURS, 0.42, 1, false), (SEVEN_DAYS, 0.18, 1, false)],
                    requests_hours_ago: vec![1, 2],
                    ..SeatSpec::new("claude", "main")
                }],
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::FiveSeatPool => Layout {
                pool: Some("seats"),
                seats: vec![
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.42, 1, false)],
                        requests_hours_ago: vec![1, 2, 3],
                        standing: Some(ranked(1, "roomy", 1.16, "pace")),
                        ..SeatSpec::new("seat-1", "s1")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.95, 1, false)],
                        requests_hours_ago: vec![1, 4],
                        standing: Some(ranked(3, "low_room", 0.1, "low_room")),
                        ..SeatSpec::new("seat-2", "s2")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.10, 20, true)],
                        standing: Some(unread(4, "stale_reading")),
                        ..SeatSpec::new("seat-3", "s3")
                    },
                    SeatSpec {
                        standing: Some(unread(4, "no_reading")),
                        ..SeatSpec::new("seat-4", "s4")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.0, 1, false)],
                        standing: Some(ranked(2, "roomy", 1.0, "unstarted")),
                        ..SeatSpec::new("seat-5", "s5")
                    },
                ],
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::PacedPool => Layout {
                pool: Some("seats"),
                seats: vec![
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.20, 1, false)],
                        requests_hours_ago: vec![1],
                        standing: Some(ranked(1, "roomy", 1.6, "pace")),
                        ..SeatSpec::new("seat-a", "a")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.20, 1, false)],
                        standing: Some(ranked(1, "roomy", 1.6, "pace")),
                        ..SeatSpec::new("seat-b", "b")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.60, 1, false), (SEVEN_DAYS, 0.35, 1, false)],
                        requests_hours_ago: vec![2],
                        standing: Some(ranked(2, "roomy", 0.8, "pace")),
                        ..SeatSpec::new(LONG_ENTRY_EAST, "c")
                    },
                    paced_long_seat(LONG_ENTRY_SNAKE, LONG_LABEL_SNAKE),
                    paced_long_seat(LONG_ENTRY_UNBROKEN, LONG_LABEL_LAB),
                    paced_long_seat(LONG_ENTRY_OPEN_END, "f"),
                    spare_seat(),
                ],
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::LoggedOut => Layout {
                keyed_entries: false,
                unusable_keyed: None,
                ..logged_out_layout()
            },
            Self::KeyUnusable => {
                let mut layout = logged_out_layout();
                layout.seats.push(SeatSpec {
                    unusable_min: Some(20),
                    ..SeatSpec::new("seat-c", SPACED_LABEL)
                });
                Layout {
                    keyed_entries: true,
                    unusable_keyed: Some(UNUSABLE_KEYED_ENTRY),
                    ..layout
                }
            }
            Self::NamedSeats => Layout {
                pool: Some("seats"),
                seats: vec![
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.42, 1, false), (SEVEN_DAYS, 0.22, 1, false)],
                        requests_hours_ago: vec![1, 2],
                        ..SeatSpec::new("seat-a", "a")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.30, 1, false), (SEVEN_DAYS, 0.18, 1, false)],
                        unusable_min: Some(40),
                        requests_hours_ago: vec![2],
                        ..SeatSpec::new("anthropic-laboratory", "laboratory")
                    },
                    SeatSpec {
                        windows: vec![(FIVE_HOURS, 0.36, 1, false), (SEVEN_DAYS, 0.20, 1, false)],
                        unusable_min: Some(40),
                        requests_hours_ago: vec![2],
                        ..SeatSpec::new("anthropic-lab-west", "plant")
                    },
                ],
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::PollFailing => Layout {
                pool: Some("main"),
                seats: vec![SeatSpec {
                    windows: vec![(FIVE_HOURS, 0.55, 16, true)],
                    poll_failing_min: Some(15),
                    requests_hours_ago: vec![1],
                    ..SeatSpec::new("claude", "main")
                }],
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: false,
            },
            Self::PassthroughHop => Layout {
                pool: Some("seats"),
                seats: vec![SeatSpec::new("seat-a", "a"), SeatSpec::new("seat-b", "b")],
                keyed_entries: false,
                unusable_keyed: None,
                hop: true,
                dense: false,
            },
            Self::Dense => Layout {
                pool: Some("seats"),
                seats: dense_seats(),
                keyed_entries: false,
                unusable_keyed: None,
                hop: false,
                dense: true,
            },
        }
    }
}

/// A two-seat pool, `seat-a` carrying traffic and `seat-b` logged out.
fn logged_out_layout() -> Layout {
    Layout {
        pool: Some("seats"),
        seats: vec![
            SeatSpec {
                windows: vec![(FIVE_HOURS, 0.30, 1, false)],
                requests_hours_ago: vec![1, 2],
                ..SeatSpec::new("seat-a", "a")
            },
            SeatSpec {
                unusable_min: Some(40),
                ..SeatSpec::new("seat-b", "b")
            },
        ],
        keyed_entries: false,
        unusable_keyed: None,
        hop: false,
        dense: false,
    }
}

/// What a case configures: its seats, all in one pool when it has a pool,
/// and whether it also has the API-key and cloud entries.
struct Layout {
    pool: Option<&'static str>,
    seats: Vec<SeatSpec>,
    keyed_entries: bool,
    /// The API-key entry whose credential is marked unreadable, when the
    /// case has the API-key entries and one of them is out.
    unusable_keyed: Option<&'static str>,
    /// Whether it also has the passthrough hop and the busy entry.
    hop: bool,
    /// Whether it also has the dense case's entries, state and report.
    dense: bool,
}

/// The dense pool, ranked as the pace rule ranks these readings with each
/// reset half a window away: `s3` first (its five-hour window not started),
/// `s1` second, `s2` near its five-hour limit and held back as low on room,
/// `s4` at its limit with an expired login and `s5`, on an entry with a
/// long name, revoked with stale readings, both unranked.
fn dense_seats() -> Vec<SeatSpec> {
    vec![
        SeatSpec {
            windows: vec![(FIVE_HOURS, 0.62, 1, false), (SEVEN_DAYS, 0.31, 1, false)],
            standing: Some(ranked(2, "roomy", 0.76, "pace")),
            ..SeatSpec::new("seat-1", "s1")
        },
        SeatSpec {
            windows: vec![(FIVE_HOURS, 0.93, 1, false), (SEVEN_DAYS, 0.58, 1, false)],
            standing: Some(ranked(3, "low_room", 0.14, "low_room")),
            ..SeatSpec::new("seat-2", "s2")
        },
        SeatSpec {
            windows: vec![(FIVE_HOURS, 0.0, 1, false), (SEVEN_DAYS, 0.22, 1, false)],
            standing: Some(ranked(1, "roomy", 1.0, "pace")),
            ..SeatSpec::new("seat-3", "s3")
        },
        SeatSpec {
            windows: vec![(FIVE_HOURS, 1.0, 2, false), (SEVEN_DAYS, 0.71, 2, false)],
            unusable_min: Some(25),
            cause: UnusableCause::Expired,
            standing: Some(unavailable("credential_unusable")),
            ..SeatSpec::new("seat-4", "s4")
        },
        SeatSpec {
            windows: vec![(FIVE_HOURS, 0.15, 30, true), (SEVEN_DAYS, 0.44, 30, true)],
            unusable_min: Some(90),
            cause: UnusableCause::Revoked,
            standing: Some(unavailable("credential_unusable")),
            ..SeatSpec::new(LONG_ENTRY_WEST, "s5")
        },
        spare_seat(),
    ]
}

/// A short-named seat alone in a second pool, with a model of its own, so
/// an Accounts view draws two pool tables whose seat names differ in
/// length. It carried no traffic.
fn spare_seat() -> SeatSpec {
    SeatSpec {
        pool: Some(SPARE_POOL),
        windows: vec![(FIVE_HOURS, 0.12, 1, false), (SEVEN_DAYS, 0.05, 1, false)],
        ..SeatSpec::new("spare", "sp")
    }
}

const SPARE_POOL: &str = "standby";

/// A paced pool seat on a long-named entry, ranked last on pace with a
/// five-hour reading like the pool's others.
fn paced_long_seat(entry: &'static str, label: &'static str) -> SeatSpec {
    SeatSpec {
        windows: vec![(FIVE_HOURS, 0.40, 1, false)],
        standing: Some(ranked(3, "roomy", 0.6, "pace")),
        ..SeatSpec::new(entry, label)
    }
}

/// Seat entry names long enough to wrap in an Accounts table's account
/// column at every supported width, beside the short ones: hyphenated,
/// snake_case, with no separator at all, and ending in an underscore.
const LONG_ENTRY_EAST: &str = "anthropic-northwind-research-team-east";
const LONG_ENTRY_WEST: &str = "anthropic-northwind-research-team-west";
const LONG_ENTRY_SNAKE: &str = "anthropic_northwind_research_team_south";
const LONG_ENTRY_UNBROKEN: &str = "anthropicnorthwindresearchteamnorthbound";
const LONG_ENTRY_OPEN_END: &str = "anthropic_northwind_research_team_";

/// Login labels too long to share a line with their entry's last piece in
/// the account column at 720 px: one whose first piece is short, one whose
/// first piece is long.
const LONG_LABEL_SNAKE: &str = "team_research_west";
const LONG_LABEL_LAB: &str = "northbound_lab";

/// One `oauth://anthropic#<label>` seat and the state the daemon holds for
/// it.
struct SeatSpec {
    entry: &'static str,
    label: &'static str,
    /// A pool of its own apart from the case's pool, with its own model; the
    /// seat is that pool's only member, so no two seats share one.
    pool: Option<&'static str>,
    /// Minutes since the seat's credential was marked unusable for `cause`.
    unusable_min: Option<i64>,
    cause: UnusableCause,
    /// `(length secs, used, reading age in minutes, stale)` per window.
    windows: Vec<(u64, f64, i64, bool)>,
    /// Minutes the seat's usage polls have been failing.
    poll_failing_min: Option<i64>,
    /// One served request per entry, this many hours ago.
    requests_hours_ago: Vec<i64>,
    /// How the pace rule ranks the seat for the pool's upstream model, as
    /// its reading stands. A case ranks its pool only when every seat has
    /// one.
    standing: Option<Standing>,
}

/// One seat's place in its pool's ranking: `(rank, tier, score, reason)`
/// as the router's placement status carries them.
#[derive(Clone, Copy)]
struct Standing {
    rank: Option<usize>,
    tier: &'static str,
    score: Option<f64>,
    reason: &'static str,
}

/// A seat with a reading to score.
const fn ranked(rank: usize, tier: &'static str, score: f64, reason: &'static str) -> Standing {
    Standing {
        rank: Some(rank),
        tier,
        score: Some(score),
        reason,
    }
}

/// A seat no request can be dispatched to, for `reason`: unranked.
const fn unavailable(reason: &'static str) -> Standing {
    Standing {
        rank: None,
        tier: "unread",
        score: None,
        reason,
    }
}

/// A dispatchable seat with no fresh reading: ranked last, with no score.
const fn unread(rank: usize, reason: &'static str) -> Standing {
    Standing {
        rank: Some(rank),
        tier: "unread",
        score: None,
        reason,
    }
}

impl SeatSpec {
    const fn new(entry: &'static str, label: &'static str) -> Self {
        Self {
            entry,
            label,
            pool: None,
            unusable_min: None,
            cause: UnusableCause::NotLoggedIn,
            windows: Vec::new(),
            poll_failing_min: None,
            requests_hours_ago: Vec::new(),
            standing: None,
        }
    }

    fn account(&self) -> String {
        format!("anthropic#{}", self.label)
    }

    /// The seat as the doctor finds it stored: its account, and whether its
    /// token is still good (an expired login's is not).
    fn stored_token(&self) -> (String, bool) {
        let expired = self.unusable_min.is_some() && self.cause == UnusableCause::Expired;
        (self.account(), !expired)
    }

    /// Whether the seat sits in the case's own pool.
    const fn in_case_pool(&self) -> bool {
        self.pool.is_none()
    }

    /// The nickname of the model that routes at the seat's pool.
    fn model(&self) -> String {
        self.pool.map_or_else(
            || SEAT_MODEL.to_string(),
            |pool| format!("{SEAT_MODEL}-{pool}"),
        )
    }
}

/// The API-key entry a case marks unreadable, and for how many minutes.
const UNUSABLE_KEYED_ENTRY: &str = "compat";
const UNUSABLE_KEYED_MIN: i64 = 15;

/// A login label holding a run of two spaces, which its copyable login
/// command keeps as written.
pub const SPACED_LABEL: &str = "night  shift";

/// The API-key and cloud entries of the empty case: `(entry, model, block)`.
const KEYED_ENTRIES: [(&str, &str, &str); 3] = [
    (
        "anthropic",
        "sonnet-api",
        "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
         credential = \"env://CASE_ANTHROPIC_KEY\"\nauth = \"x-api-key\"\n",
    ),
    (
        "compat",
        "glm",
        "format = \"openai-chat\"\nbase_url = \"https://compat.example/v1\"\n\
         credential = \"env://CASE_COMPAT_KEY\"\nauth = \"bearer\"\n",
    ),
    (
        "bed",
        "bedclaude",
        "format = \"bedrock-invoke\"\ncloud = { name = \"aws\", region = \"us-east-1\" }\n\
         credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n",
    ),
];

fn config_text(layout: &Layout) -> String {
    let mut text = format!("version = {}\n", routectl_router::CURRENT_CONFIG_VERSION);
    for seat in &layout.seats {
        text.push_str(&format!(
            "[providers.{}]\nformat = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#{}\"\nauth = \"bearer\"\n",
            seat.entry, seat.label
        ));
    }
    if let Some(pool) = layout.pool {
        let members: Vec<String> = layout
            .seats
            .iter()
            .filter(|seat| seat.in_case_pool())
            .map(|seat| format!("\"{}\"", seat.entry))
            .collect();
        text.push_str(&format!(
            "[pools.{pool}]\nmembers = [{}]\n[models.{SEAT_MODEL}]\nprovider = \"{pool}\"\n\
             upstream = \"{UPSTREAM}\"\n",
            members.join(", ")
        ));
    }
    for (seat, pool) in layout
        .seats
        .iter()
        .filter_map(|seat| seat.pool.map(|pool| (seat, pool)))
    {
        text.push_str(&format!(
            "[pools.{pool}]\nmembers = [\"{}\"]\n[models.{}]\nprovider = \"{pool}\"\n\
             upstream = \"{UPSTREAM}\"\n",
            seat.entry,
            seat.model()
        ));
    }
    if layout.hop {
        text.push_str(&hop_config_text());
    }
    if layout.dense {
        text.push_str(&dense::config_text());
    }
    if layout.keyed_entries {
        for (entry, model, block) in KEYED_ENTRIES {
            text.push_str(&format!(
                "[providers.{entry}]\n{block}[models.{model}]\nprovider = \"{entry}\"\n\
                 upstream = \"{UPSTREAM}\"\n"
            ));
        }
    }
    text
}

/// The passthrough hop's entry: `(nickname, upstream)` per model on it.
const HOP_MODELS: [(&str, &str); 3] = [
    ("pt-opus", "claude-opus-5-5"),
    ("pt-codex-sol", "claude-codex-sol"),
    ("pt-codex-terra", "claude-codex-terra"),
];
const HOP_ENTRY: &str = "passthrough";
/// The entry and model beside the hop that carried traffic.
const BUSY_ENTRY: &str = "busy";
const BUSY_MODEL: &str = "busy-model";
/// How long the hop's circuits have been open.
const HOP_OPEN_MIN: u64 = 6;

fn hop_config_text() -> String {
    let mut text = format!(
        "[providers.{HOP_ENTRY}]\nformat = \"anthropic-messages\"\n\
         base_url = \"https://hop.example.invalid\"\n\
         credential = \"env://CASE_HOP_KEY\"\nauth = \"x-api-key\"\n\
         [providers.{BUSY_ENTRY}]\nformat = \"openai-chat\"\n\
         base_url = \"https://busy.example.invalid/v1\"\n\
         credential = \"env://CASE_BUSY_KEY\"\nauth = \"bearer\"\n\
         [models.{BUSY_MODEL}]\nprovider = \"{BUSY_ENTRY}\"\nupstream = \"{UPSTREAM}\"\n"
    );
    for (nickname, upstream) in HOP_MODELS {
        text.push_str(&format!(
            "[models.{nickname}]\nprovider = \"{HOP_ENTRY}\"\nupstream = \"{upstream}\"\n"
        ));
    }
    text
}

/// The hop's three targets open after a server error, and the busy model
/// closed after an ok request.
fn hop_targets() -> Vec<RouteTargetStatus> {
    let open = ProviderGateStatus {
        reason: Some(EligibilityReason::BreakerOpen),
        circuit: CircuitPhase::Open,
        circuit_open_elapsed: Some(Duration::from_mins(HOP_OPEN_MIN)),
        first_opened_elapsed: Some(Duration::from_mins(HOP_OPEN_MIN)),
        last_outcome: Some(LastOutcome::Http5xx),
        last_outcome_elapsed: Some(Duration::from_mins(HOP_OPEN_MIN)),
        ..closed(true)
    };
    let mut targets: Vec<RouteTargetStatus> = HOP_MODELS
        .iter()
        .map(|&(nickname, upstream)| RouteTargetStatus {
            upstream: upstream.to_string(),
            learned_lane: StateKey::parse(&format!("{HOP_ENTRY}#{upstream}")),
            ..target(nickname, HOP_ENTRY, None, &format!("#{HOP_ENTRY}"), open)
        })
        .collect();
    targets.push(target(
        BUSY_MODEL,
        BUSY_ENTRY,
        None,
        &format!("#{BUSY_ENTRY}"),
        closed(true),
    ));
    targets
}

/// A case with its ledger seeded, ready to answer the page's reads at any
/// instant. The ledger's rows sit their hours before the instant it was
/// opened at.
pub struct CaseSource {
    layout: Layout,
    config: Config,
    raw_config: String,
    listen_addr: String,
    db_path: PathBuf,
    _ledger: tempfile::TempDir,
}

impl CaseSource {
    /// Seed `case`'s ledger relative to `now_ms`. `listen_addr` is the
    /// address the config panel names as the daemon's listener.
    pub fn open(case: UiCase, now_ms: i64, listen_addr: &str) -> Self {
        let layout = case.layout();
        let raw_config = config_text(&layout);
        let config: Config = toml::from_str(&raw_config).expect("the case config parses");
        let ledger = tempfile::tempdir().expect("a temp dir");
        let db_path = ledger.path().join("usage.db");
        let ids: Vec<String> = layout
            .seats
            .iter()
            .flat_map(|seat| {
                seat.requests_hours_ago
                    .iter()
                    .map(move |hours| format!("{}-{hours}h", seat.entry))
            })
            .collect();
        let accounts: Vec<String> = layout.seats.iter().map(SeatSpec::account).collect();
        let models: Vec<String> = layout.seats.iter().map(SeatSpec::model).collect();
        let mut seeds = Vec::new();
        let mut next_id = ids.iter();
        for ((seat, account), model) in layout.seats.iter().zip(&accounts).zip(&models) {
            for &hours in &seat.requests_hours_ago {
                let id = next_id.next().expect("one id per request");
                seeds.push((
                    id.as_str(),
                    hours,
                    model.as_str(),
                    Some(model.as_str()),
                    Some(seat.entry),
                    Some(account.as_str()),
                    "ok",
                    None,
                ));
            }
        }
        if layout.hop {
            for (id, hours) in [("busy-1", 1), ("busy-2", 30)] {
                seeds.push((
                    id,
                    hours,
                    BUSY_MODEL,
                    Some(BUSY_MODEL),
                    Some(BUSY_ENTRY),
                    None,
                    "ok",
                    None,
                ));
            }
        }
        super::query::fixture::seed_ledger(&db_path, &seeds, now_ms);
        if layout.dense {
            super::query::fixture::seed_rows(&db_path, &dense::ledger_rows(now_ms));
            std::fs::write(db_path.with_file_name("prices.json"), dense::prices_json())
                .expect("write the case price table");
        }
        Self {
            layout,
            config,
            raw_config,
            listen_addr: listen_addr.to_string(),
            db_path,
            _ledger: ledger,
        }
    }

    /// The `/status` aggregate at `now_ms`.
    pub fn aggregate(&self, now_ms: i64) -> Value {
        let state = self.state(now_ms);
        let as_of = utc_rfc3339(now_ms);
        let (models, config, doctor, failing) = if self.layout.dense {
            self.dense_panels(&state, now_ms)
        } else {
            (
                super::models::fixture::models_panel_of(
                    &self.config,
                    state.targets.clone(),
                    state.credentials.clone(),
                    now_ms,
                ),
                super::config::fixture::config_panel_for(
                    &self.config,
                    &self.listen_addr,
                    as_of.clone(),
                ),
                super::doctor::fixture::clean_doctor_panel(
                    self.config.clone(),
                    state.targets.clone(),
                    as_of.clone(),
                ),
                Vec::new(),
            )
        };
        let aggregate = StatusAggregate {
            panels: AggregatePanels {
                health: super::health::fixture::health_panel_for(
                    &self.config,
                    state.targets.clone(),
                    state.pools.clone(),
                    (running_driver(now_ms), running_driver(now_ms)),
                    now_ms,
                ),
                config,
                doctor,
                accounts: Panel::available(
                    super::accounts::SCHEMA_VERSION,
                    as_of,
                    build_from_sources(self.account_sources(&state, now_ms)),
                ),
                attention: super::attention::fixture::attention_panel_of(
                    self.attention_sources(state, failing, now_ms),
                ),
                models,
            },
        };
        serde_json::to_value(aggregate).expect("the aggregate serializes")
    }

    /// The dense case's models, config and doctor panels, and the report's
    /// failing findings.
    fn dense_panels(&self, state: &CaseState, now_ms: i64) -> DensePanels {
        let as_of = utc_rfc3339(now_ms);
        let report = dense::doctor_report(
            &self.config,
            &self.raw_config,
            self.layout
                .seats
                .iter()
                .map(SeatSpec::stored_token)
                .collect(),
            now_ms,
        );
        let failing = dense::failing(&report);
        (
            dense::models_panel(&self.config, state, now_ms),
            super::config::fixture::config_panel_priced(
                &self.config,
                Some(&dense::price_table()),
                &self.listen_addr,
                as_of.clone(),
            ),
            dense::doctor_panel(report, &self.config, state, as_of),
            failing,
        )
    }

    /// The route's answer to a QUERY `body` at `now_ms` (windows in UTC), or
    /// `None` for a body outside its vocabulary.
    pub fn query(&self, body: &[u8], now_ms: i64) -> Option<Value> {
        let panel =
            super::query::fixture::query_answer(&self.db_path, self.config.clone(), body, now_ms)?;
        Some(serde_json::to_value(panel).expect("the query panel serializes"))
    }

    fn state(&self, now_ms: i64) -> CaseState {
        let mut state = CaseState::default();
        for seat in &self.layout.seats {
            self.add_seat(&mut state, seat, now_ms);
        }
        if let Some(pool) = self.layout.pool {
            let members = || self.layout.seats.iter().filter(|seat| seat.in_case_pool());
            let out = members().filter(|seat| seat.unusable_min.is_some()).count();
            let configured = members().count();
            state.pools.push(PoolEligibility {
                pool: pool.to_string(),
                configured,
                eligible: configured - out,
                by_reason: if out == 0 {
                    Vec::new()
                } else {
                    vec![(EligibilityReason::CredentialUnusable, out)]
                },
            });
        }
        for (seat, pool) in self
            .layout
            .seats
            .iter()
            .filter_map(|seat| seat.pool.map(|pool| (seat, pool)))
        {
            let out = usize::from(seat.unusable_min.is_some());
            state.pools.push(PoolEligibility {
                pool: pool.to_string(),
                configured: 1,
                eligible: 1 - out,
                by_reason: if out == 0 {
                    Vec::new()
                } else {
                    vec![(EligibilityReason::CredentialUnusable, out)]
                },
            });
        }
        if self.layout.hop {
            state.targets.extend(hop_targets());
            for entry in [HOP_ENTRY, BUSY_ENTRY] {
                state
                    .credentials
                    .insert(format!("#{entry}"), AccountCredential::usable());
            }
        }
        if self.layout.dense {
            dense::add_targets(&mut state);
        }
        if self.layout.keyed_entries {
            for (entry, model, _) in KEYED_ENTRIES {
                self.add_keyed_entry(&mut state, entry, model, now_ms);
            }
        }
        state
    }

    /// One API-key or cloud entry's target and credential: usable, or
    /// unreadable for the case's marked entry.
    fn add_keyed_entry(&self, state: &mut CaseState, entry: &str, model: &str, now_ms: i64) {
        let account = format!("#{entry}");
        let (gate, credential) = if self.layout.unusable_keyed == Some(entry) {
            let cause = UnusableCause::Unreadable;
            let gate = ProviderGateStatus {
                reason: Some(EligibilityReason::CredentialUnusable),
                credential_unusable: Some(CredentialUnusableStatus {
                    cause,
                    since_elapsed: Duration::from_mins(UNUSABLE_KEYED_MIN.unsigned_abs()),
                }),
                ..closed(false)
            };
            let credential = AccountCredential::unusable(
                cause,
                now_ms - UNUSABLE_KEYED_MIN * MIN_MS,
                &SeatFix::of(&self.config, entry),
            );
            (gate, credential)
        } else {
            (closed(false), AccountCredential::usable())
        };
        state
            .targets
            .push(target(model, entry, None, &account, gate));
        state.credentials.insert(account, credential);
    }

    fn add_seat(&self, state: &mut CaseState, seat: &SeatSpec, now_ms: i64) {
        let account = seat.account();
        let served = !seat.requests_hours_ago.is_empty();
        let gate = seat.unusable_min.map_or_else(
            || closed(served),
            |minutes| ProviderGateStatus {
                reason: Some(EligibilityReason::CredentialUnusable),
                credential_unusable: Some(CredentialUnusableStatus {
                    cause: seat.cause,
                    since_elapsed: Duration::from_mins(minutes.unsigned_abs()),
                }),
                ..closed(served)
            },
        );
        state.targets.push(target(
            &format!("{}#{}", seat.model(), seat.entry),
            seat.entry,
            Some(seat.label),
            &account,
            gate,
        ));
        let credential = seat
            .unusable_min
            .map_or_else(AccountCredential::usable, |minutes| {
                AccountCredential::unusable(
                    seat.cause,
                    now_ms - minutes * MIN_MS,
                    &SeatFix::of(&self.config, seat.entry),
                )
            });
        state.credentials.insert(account.clone(), credential);
        if let Some(pool) = seat.pool.or(self.layout.pool) {
            state
                .account_pools
                .insert(account.clone(), vec![pool.to_string()]);
        }
        if let Some(reading) = reading(seat, now_ms) {
            state.readings.push(reading);
        }
        state.poll.push(SeatPollSnapshot {
            account,
            vendor: UsageVendor::Anthropic,
            awaiting_login: seat.unusable_min.is_some(),
            last_attempt_ms: seat.unusable_min.is_none().then_some(now_ms - MIN_MS),
            last_result: match (seat.unusable_min, seat.poll_failing_min) {
                (Some(_), _) => None,
                (None, Some(_)) => Some("http"),
                (None, None) => Some("accepted"),
            },
            next_due_ms: Some(now_ms + 4 * MIN_MS),
            failure_since_ms: seat
                .poll_failing_min
                .map(|minutes| now_ms - minutes * MIN_MS),
        });
    }

    fn account_sources(&self, state: &CaseState, now_ms: i64) -> AccountSources {
        let identities = AccountIdentities::from_config(&self.config);
        let subscriptions = identities
            .iter()
            .map(|(account, identity)| {
                let flag = is_subscription(&self.config, &identity.provider_entry);
                (account.to_string(), flag)
            })
            .collect();
        AccountSources {
            refresh_failures: BTreeMap::new(),
            identities,
            readings: readings(state.readings.clone()),
            poll: Some(poll_snapshot(state.poll.clone())),
            history: AccountReadingHistory::default(),
            poll_driver: running_driver(now_ms),
            refresh_driver: running_driver(now_ms),
            placement: placement_of(&self.layout),
            pools: state.account_pools.clone(),
            subscriptions,
            credentials: state.credentials.clone(),
            now_ms,
        }
    }

    fn attention_sources(
        &self,
        state: CaseState,
        doctor_findings: Vec<Finding>,
        now_ms: i64,
    ) -> AttentionSources {
        let identities = AccountIdentities::from_config(&self.config);
        let fixes = identities
            .iter()
            .map(|(account, identity)| {
                let fix = SeatFix::of(&self.config, &identity.provider_entry);
                (account.to_string(), fix)
            })
            .collect();
        AttentionSources {
            now_ms,
            pools: state.pools,
            targets: state.targets,
            load_failures: Vec::new(),
            request_limits: Vec::new(),
            identities,
            credentials: state.credentials,
            fixes,
            readings: readings(state.readings),
            poll: Some(poll_snapshot(state.poll)),
            refresh_failures: BTreeMap::new(),
            drivers: DriverReads {
                refresh: running_driver(now_ms),
                poll: running_driver(now_ms),
                uptime: Duration::from_hours(2),
            },
            managed_accounts: managed_seats(&self.config).len(),
            record_loss: LedgerHealth::default(),
            doctor_findings: Some(doctor_findings),
        }
    }
}

/// The dense case's models, config and doctor panels, and the report's
/// failing findings.
type DensePanels = (
    Panel<super::models::ModelsPanel>,
    Panel<super::config::ConfigPanel>,
    Panel<super::doctor::DoctorPanel>,
    Vec<Finding>,
);

/// The router-side state one read of a case copies out, before either
/// panel's builder runs.
#[derive(Default)]
struct CaseState {
    targets: Vec<RouteTargetStatus>,
    pools: Vec<PoolEligibility>,
    account_pools: BTreeMap<String, Vec<String>>,
    credentials: BTreeMap<String, AccountCredential>,
    readings: Vec<AccountReading>,
    poll: Vec<SeatPollSnapshot>,
}

fn target(
    state_key: &str,
    entry: &str,
    login_label: Option<&str>,
    account: &str,
    gate: ProviderGateStatus,
) -> RouteTargetStatus {
    RouteTargetStatus {
        state_key: state_key.to_string(),
        nickname: state_key.split('#').next().unwrap_or(state_key).to_string(),
        provider_name: entry.to_string(),
        upstream: UPSTREAM.to_string(),
        seat_label: login_label.map(|_| entry.to_string()),
        account: Some(account.to_string()),
        login_label: login_label.map(str::to_string),
        learned_lane: StateKey::parse(&format!("{entry}#{UPSTREAM}")),
        gate,
    }
}

/// A closed, dispatchable gate; `served` targets settled an ok request a
/// minute ago, the rest have settled nothing yet.
fn closed(served: bool) -> ProviderGateStatus {
    ProviderGateStatus {
        reason: None,
        rpm_available: None,
        circuit: CircuitPhase::Closed,
        half_open_probe_in_flight: false,
        circuit_open_elapsed: None,
        first_opened_elapsed: None,
        last_outcome: served.then_some(LastOutcome::Ok),
        last_outcome_elapsed: served.then_some(Duration::from_mins(1)),
        credential_park: None,
        credential_unusable: None,
    }
}

fn at_ms(ms: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis(ms.unsigned_abs())
}

/// The seat's meter reading, or `None` for a seat nothing was read for. A
/// window at zero has not started, so it has no reset.
fn reading(seat: &SeatSpec, now_ms: i64) -> Option<AccountReading> {
    if seat.windows.is_empty() {
        return None;
    }
    let windows: Vec<AccountWindow> = seat
        .windows
        .iter()
        .map(|&(length_secs, used, age_min, stale)| {
            let observed_ms = now_ms - age_min * MIN_MS;
            let started = used > 0.0;
            AccountWindow {
                window: ReadingWindow {
                    length_secs,
                    class: if length_secs <= 86_400 {
                        LengthClass::Short
                    } else {
                        LengthClass::Long
                    },
                    scope: None,
                    used,
                    reset: started.then(|| at_ms(now_ms + (length_secs as i64) * 500)),
                    started: if started { Started::Yes } else { Started::No },
                },
                source: ReadingSource::Poll,
                observed_at: at_ms(observed_ms),
                age: Some(Duration::from_mins(age_min.unsigned_abs())),
                stale,
                kept: false,
            }
        })
        .collect();
    let newest_ms = now_ms - seat.windows.iter().map(|w| w.2).min().unwrap_or(0) * MIN_MS;
    Some(AccountReading {
        account: seat.account(),
        report: ReportState::Windows,
        windows,
        last_accepted: Some(LastReading {
            observed_at: at_ms(newest_ms),
            source: ReadingSource::Poll,
            fresh: Duration::from_millis((now_ms - newest_ms).unsigned_abs()) <= STALE_AFTER,
        }),
        billing: Billing::Unknown,
        billing_fresh: false,
    })
}

const fn readings(accounts: Vec<AccountReading>) -> AccountReadings {
    AccountReadings {
        accounts,
        rejections: RejectionTotals {
            invalid_utilization: 0,
            expired_reset: 0,
            implausible_reset: 0,
            overflow: 0,
            contradictory: 0,
            unknown_length: 0,
            invalid_started: 0,
            malformed_body: 0,
        },
        refused_by_admission: 0,
        corrections_confirmed: 0,
    }
}

/// The case pool's ranking for its upstream model, from each seat's
/// standing, or no ranking when the case gives its seats none.
fn placement_of(layout: &Layout) -> PlacementStatus {
    let members = || layout.seats.iter().filter(|seat| seat.in_case_pool());
    let standings: Option<Vec<Standing>> = members().map(|seat| seat.standing).collect();
    let pools = match (layout.pool, standings) {
        (Some(pool), Some(standings)) if !standings.is_empty() => vec![PoolPlacement {
            pool: pool.to_string(),
            model: UPSTREAM.to_string(),
            seats: members()
                .zip(standings)
                .map(|(seat, standing)| SeatPlacement {
                    account: Some(seat.account()),
                    rank: standing.rank,
                    tier: standing.tier,
                    score: standing.score,
                    reason: standing.reason,
                })
                .collect(),
        }],
        _ => Vec::new(),
    };
    PlacementStatus {
        births: PlacementBirths::default(),
        moves: PlacementMoves::default(),
        cap_forced_moves: 0,
        pools,
    }
}

const fn poll_snapshot(seats: Vec<SeatPollSnapshot>) -> PollStateSnapshot {
    PollStateSnapshot {
        seats,
        paused_until_ms: Vec::new(),
        switched_off: false,
    }
}

/// A seat driver that swept clean a minute ago.
const fn running_driver(now_ms: i64) -> SeatDriverHealthSnapshot {
    SeatDriverHealthSnapshot {
        running: true,
        last_sweep_ms: Some(now_ms - MIN_MS),
        last_good_sweep_ms: Some(now_ms - MIN_MS),
        sweeps: 24,
        transient: 0,
        definitive: 0,
    }
}

#[path = "ui_case_dense.rs"]
mod dense;

#[cfg(test)]
#[path = "ui_case_fixtures_tests.rs"]
mod tests;
