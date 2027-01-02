//! SQLite DDL for the usage-accounting store.
//!
//! One column per `UsageRecord` field (see `record.rs`) for every WRITTEN
//! column, with matching null-ability: `Option<T>` fields are NULLable;
//! non-`Option` fields are NOT NULL, except the v18 request-observation
//! columns, the v19 skip counts and the v20 walk counts, which are
//! non-`Option` in the record but NULLable on disk so rows written before
//! them need no rewrite. The DDL additionally retains fourteen
//! intentionally write-stopped legacy columns (`strategy`,
//! `reduction_strategy`, `selection_decision` and the eleven `would_trim_*`
//! columns) that have no `UsageRecord` field: new rows store NULL in them, old
//! databases keep opening, and older binaries that still name them in their
//! INSERT can write to the file. Historical values stay readable in `strategy`,
//! `reduction_strategy` and `selection_decision`. The usage writer sets the
//! eleven `would_trim_*` columns to NULL once per database
//! (`speculative_clear.rs`); a value an older binary adds after that stays.
//! Timestamps are epoch-millis `INTEGER`; JSON columns are `TEXT`
//! (JSON1-queryable); the two quota-utilization ratios are `REAL`.

/// Current on-disk schema version. The migrate-on-open ladder advances a
/// freshly-created or older DB to this version. Bump alongside a new
/// migration step in `migrate.rs`.
pub const SCHEMA_VERSION: i64 = 24;

/// `meta` key holding the DB creation timestamp (epoch ms).
pub const META_CREATED_AT_MS: &str = "created_at_ms";

/// `meta` key mirroring the schema version at creation time. The
/// authoritative version is `PRAGMA user_version`; this row is a
/// human-readable convenience for inspection / debugging.
pub const META_SCHEMA_VERSION: &str = "schema_version";

/// `meta` key recording that the one-time legacy capability-observation purge
/// has run; its value is the number of rows that purge deleted. Its presence is
/// what makes the purge run at most once per database.
pub const META_LEGACY_CAPABILITY_PURGE: &str = "legacy_capability_purge_deleted";

/// `meta` key recording that the one-time clear of the `would_trim_*` columns
/// has finished. Its value is the number of rows changed by the process that
/// finished it, not by earlier ones that were stopped part way. Its presence is
/// what keeps the clear from running again.
pub const META_SPECULATIVE_CLEAR: &str = "speculative_measurements_cleared";

/// DDL for the `requests` table.
///
/// The `outcome` CHECK tokens MUST match `Outcome::as_str()` in
/// `record.rs` -- that enum is the source of truth for this closed set.
/// `request_id` is UNIQUE: it is the idempotency key, and the future
/// writer uses `INSERT OR IGNORE` to drop duplicate captures.
pub const CREATE_REQUESTS_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS requests (
    -- IDENTITY
    ts_start        INTEGER NOT NULL,
    ts_end          INTEGER NOT NULL,
    request_id      TEXT    NOT NULL UNIQUE,
    ingress_dialect TEXT    NOT NULL,
    requested_model TEXT    NOT NULL,
    alias           TEXT    NOT NULL,
    model           TEXT,
    upstream        TEXT,
    provider        TEXT,
    provider_kind   TEXT,
    seat            TEXT,
    session_id      TEXT,

    -- SHAPE
    stream          INTEGER NOT NULL,
    max_tokens_req  INTEGER,
    tool_count      INTEGER NOT NULL,
    thinking_req    INTEGER,
    thinking_req_kind TEXT,
    msg_count       INTEGER NOT NULL,
    service_tier    TEXT,

    -- OUTCOME (CHECK tokens mirror Outcome::as_str in record.rs)
    outcome         TEXT    NOT NULL CHECK (outcome IN (
                        'ok',
                        'upstream_error',
                        'client_disconnect',
                        'timeout',
                        'cancelled',
                        'gate_blocked'
                    )),
    -- http_status is the client-transport status: 200 for a delivered
    -- non-streaming body and for a committed SSE head; a mid-stream
    -- provider failure keeps 200 and is carried by outcome / error_class /
    -- stream_stage, never by this column. Streaming rows written before the
    -- commit-point fix are NULL and are not back-migrated.
    http_status     INTEGER,
    error_class     TEXT,
    finish_reason   TEXT,
    attempt_count   INTEGER NOT NULL,
    fallback_count  INTEGER NOT NULL,

    -- TIMING
    latency_ms      INTEGER NOT NULL,
    ttfb_ms         INTEGER,

    -- TOKENS
    input_tokens    INTEGER,
    output_tokens   INTEGER,
    reasoning_tokens INTEGER,
    cache_read      INTEGER,
    cache_write_5m  INTEGER,
    cache_write_1h  INTEGER,
    server_tool_use TEXT,

    -- QUOTA snapshot
    quota_claim     TEXT,
    quota_status    TEXT,
    quota_overage_status TEXT,
    quota_utilization    REAL,
    quota_overage_utilization REAL,
    quota_reset     INTEGER,
    quota_extras    TEXT,

    -- EXTENSIBILITY
    extra           TEXT,

    -- AUTO-CACHE DECISION (v2): the per-request auto-cache strategy token.
    -- DEPRECATED (0.9.x): write-stopped; NULL for rows written at or after
    -- this version. Retained so the fresh and migrated shapes stay
    -- identical (a v1 DB reaches this shape via
    -- `ALTER TABLE ... ADD COLUMN strategy`, which always appends).
    strategy        TEXT,

    -- CONTEXT-REDUCTION DECISION (v3): the per-request reduction strategy
    -- token. DEPRECATED (0.9.x): write-stopped; NULL for rows written at or
    -- after this version. Retained so the fresh and migrated shapes stay
    -- identical (a v2 DB reaches this shape via
    -- `ALTER TABLE ... ADD COLUMN reduction_strategy`, which always appends).
    reduction_strategy TEXT,

    -- SEAT-SELECTION DECISION (v4): the per-request seat-selection decision
    -- token for the served target's home seat. DEPRECATED (0.9.x):
    -- write-stopped; NULL for rows written at or after this version.
    -- Retained so the fresh and migrated shapes stay identical (a v3 DB
    -- reaches this shape via `ALTER TABLE ... ADD COLUMN
    -- selection_decision`, which always appends).
    selection_decision TEXT,

    -- STEADY-STATE WOULD-TRIM ADVISORY (v5): write-stopped; new rows store
    -- NULL. Older rows may hold an estimate of a trim that was never applied:
    -- `would_trim_tokens` is the estimated freed-token count and
    -- `would_trim_break_even_k` the reuse count at which that trim would have
    -- paid for itself. Appended last so these columns land in the same ordinal
    -- position whether the DB was created fresh at v5 or migrated from v4 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends).
    would_trim_tokens INTEGER,
    would_trim_break_even_k REAL,

    -- STEADY-STATE WOULD-TRIM K FLOOR (v6): write-stopped; new rows store
    -- NULL. Older rows may hold the lower confidence bound of the session's
    -- estimated prefix reuse. Appended last so it lands in the same ordinal
    -- position whether the DB was created fresh at v6 or migrated from v5 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends).
    would_trim_k_floor REAL,

    -- SHADOW MISFIRE MONITOR (v7): write-stopped; new rows store NULL. Older
    -- rows may hold 0 (the trimmed prefix was byte-identical to the prior
    -- turn's) or 1 (it shifted). Appended last so it lands in the same ordinal
    -- position whether the DB was created fresh at v7 or migrated from v6 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends).
    would_trim_shadow_misfire INTEGER,

    -- NEAR-LOSSLESS ATTRIBUTION (v8): write-stopped; new rows store NULL in
    -- all seven. In older rows `would_trim_dedup_tokens` and
    -- `would_trim_supersession_tokens` are per-heuristic freed-token estimates;
    -- `would_trim_path_units` / `would_trim_path_extractable` are a count pair
    -- to be read as SUM/SUM, not a rate; `would_trim_recorder_version` is
    -- non-NULL only where the recorder ran; `would_trim_raw_marks` is a capped
    -- JSON blob of per-mark ordering; and `would_trim_context_fraction` is
    -- NULL when the context window was unknown. Appended last so these columns
    -- land in the same ordinal position whether the DB was created fresh at v8
    -- or migrated from v7 via `ALTER TABLE ... ADD COLUMN` (which always
    -- appends).
    would_trim_dedup_tokens INTEGER,
    would_trim_supersession_tokens INTEGER,
    would_trim_path_units INTEGER,
    would_trim_path_extractable INTEGER,
    would_trim_recorder_version INTEGER,
    would_trim_raw_marks TEXT,
    would_trim_context_fraction REAL,

    -- RESOLVED FAILURE CLASS (v12): the canonical kebab failure-class token
    -- (FailureClass::class_token) for a request that failed after a target was
    -- evaluated, also when nothing was sent to it, stamped by the CLI capture.
    -- NULL for a success, for a failure before any target was evaluated (it
    -- reads back as unclassified), and when the class has no token (Unknown).
    -- Appended last so this column lands in the
    -- same ordinal position whether the DB was created fresh at v12 or migrated
    -- from v11 via ALTER TABLE ... ADD COLUMN resolved_class (which always
    -- appends). No backfill -- older rows stay NULL.
    resolved_class  TEXT,

    -- TOKEN-ESTIMATE CALIBRATION EVIDENCE (v14): the raw (estimate, actual)
    -- pair for one served request, so a per-lane correction factor can be
    -- learned offline or in memory from raw evidence rather than a
    -- pre-averaged ratio. `calib_estimated_tokens` is routectl's own
    -- byte-heuristic estimate of the dispatched payload;
    -- `calib_prompt_tokens` is the upstream's own cache-INCLUSIVE prompt
    -- total, recorded only on a success and only when nonzero (an unreported
    -- total arrives as a real 0 and would train the factor on a data bug).
    -- Both NULL on any row that is not a success with a reported total; a
    -- NULL in either column simply makes the row inadmissible as evidence,
    -- which is why there is no CHECK tying them together.
    --
    -- `calib_prompt_tokens` is NOT derivable from `input_tokens + cache_read
    -- + cache_write_5m + cache_write_1h`: `input_tokens` is cache-EXCLUSIVE
    -- and its subtraction uses the AGGREGATE cache-creation total, which is
    -- not itself persisted (only the per-TTL split is, and that split is
    -- frequently absent). Such a derivation is short by the whole
    -- cache-creation total on the majority of cache-reusing rows, which
    -- biases a learned factor LOW -- the direction that makes a corrected
    -- estimate too small. Hence the direct column.
    --
    -- Appended last so these columns land in the same ordinal position
    -- whether the DB was created fresh at v14 or migrated from v13 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends). No backfill --
    -- older rows stay NULL.
    calib_estimated_tokens INTEGER,
    calib_prompt_tokens INTEGER,

    -- CONTEXT-REDUCTION OUTCOME (v15): the per-request lossless-minifier
    -- outcome and its four effect counters, persisted for every dispatched
    -- request. `reduction_decision` carries the SAME token vocabulary the
    -- dispatch log emits (`applied`, `skipped:disabled`, `skipped:no-tail`,
    -- `skipped:nothing-to-strip`, `skipped:unknown`) and records the TERMINAL
    -- target's outcome; the four counters aggregate across fallback-entry
    -- preparations (a same-target network retry reuses the prepared request
    -- and never re-counts). `reduction_strings_skipped` counts targets left
    -- untouched (non-JSON or already compact); `reduction_strings_rejected`
    -- counts targets that parsed as JSON but whose re-parse equality guard
    -- declined -- the two are deliberately separate because a skip is a
    -- permanent ceiling while a rejection is a fail-closed invariant alarm
    -- (structurally unreachable with the current minifier, so nonzero means a
    -- minifier defect, not traffic headroom).
    -- `reduction_bytes_saved` is exact bytes removed from prepared outbound
    -- payloads, NOT billed tokens; the token estimate is derived on read
    -- (bytes / 4) and is deliberately never persisted, so there is one source
    -- of truth.
    --
    -- This is a NEW column, not the write-stopped v3 `reduction_strategy`
    -- above: NULL there means write-stopped to existing readers, and reusing
    -- the name would make historical and current rows indistinguishable.
    --
    -- Appended last so these columns land in the same ordinal position
    -- whether the DB was created fresh at v15 or migrated from v14 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends). No backfill --
    -- older rows stay NULL.
    reduction_decision TEXT,
    reduction_strings_compressed INTEGER,
    reduction_strings_skipped INTEGER,
    reduction_strings_rejected INTEGER,
    reduction_bytes_saved INTEGER,

    -- CACHE-BREAKPOINT DECISIONS (v16): the per-request cache-injection
    -- decision at each of the two placement regions, plus the prefix-rewrite
    -- epoch event. `cache_front_decision` / `cache_terminal_decision` carry the
    -- SAME token vocabulary the `cache_auto_decision` log emits
    -- (`auto_emitted`, `caller_supplied`, `volatile_vetoed`,
    -- `auto_skipped:global_disabled`, `auto_skipped:provider_disabled`,
    -- `auto_skipped:no_capability`, `auto_skipped:breakpoint_cap`,
    -- `auto_skipped:validation_rolled_back`, `auto_skipped:no_placement_region`,
    -- `auto_skipped:k_below_break_even`)
    -- -- one contract-frozen vocabulary across log and ledger, never the
    -- write-stopped v1 `strategy` column above.
    --
    -- `prefix_epoch_event` is an INTEGER fact: 0 = stable (the cacheable prefix
    -- was byte-identical to the prior turn's), 1 = rewritten (the prefix
    -- shifted), 2 = reseeded (the prefix got shorter, so the baseline was
    -- replaced). NULL whenever there was no comparable prior prefix to classify
    -- against: no session key, the session's first turn, the first turn after a
    -- process restart, or the first turn after the session was evicted from the
    -- detector's bounded store. NULL too when the detector never ran: a token
    -- count, or a request refused before dispatch. NULL is therefore an ABSENCE
    -- of evidence, never a measured `stable`.
    --
    -- There is deliberately NO per-marker OUTCOME column: providers report
    -- cache-write tokens only in aggregate, so per-breakpoint economic
    -- attribution would be fabricated. The economic outcome stays with
    -- `cache_write_5m` / `cache_read`.
    --
    -- Appended last so these columns land in the same ordinal position
    -- whether the DB was created fresh at v16 or migrated from v15 via
    -- `ALTER TABLE ... ADD COLUMN` (which always appends). No backfill --
    -- older rows stay NULL.
    cache_front_decision TEXT,
    cache_terminal_decision TEXT,
    prefix_epoch_event INTEGER,

    -- REQUEST OBSERVATION (v18): what kind of request this row records and
    -- what went missing or was repaired while serving it. `operation` is the
    -- closed `Operation` token (`inference`, `count_tokens`); `probe` is 1 for
    -- a capability probe request, else 0; `harness` is the closed `Harness`
    -- token (`claude_code`, `codex_cli`, `other`) classified from the client's
    -- user-agent, which itself is never stored. The five counts are per client
    -- request: wire-check losses, distinct translation drops, local refusals,
    -- field repairs, and streams that ended without a terminal event.
    --
    -- Nullable with no default and no CHECK so the step stays a schema-text
    -- edit (no row rewrite) and a v17 binary handed the file back is
    -- unaffected. The writer always binds a value, so NULL marks a row written
    -- before this version; readers take it as `inference`, not a probe,
    -- `other`, and 0 respectively. Appended last so these columns land in the
    -- same ordinal position whether the DB was created fresh at v18 or
    -- migrated from v17 via `ALTER TABLE ... ADD COLUMN` (which always
    -- appends). No backfill.
    operation       TEXT,
    probe           INTEGER,
    harness         TEXT,
    wire_losses     INTEGER,
    translation_drops INTEGER,
    local_refusals  INTEGER,
    field_repairs   INTEGER,
    missing_terminals INTEGER,

    -- TARGET SKIPS (v19): per client request, how many targets were passed
    -- over without an attempt, one count per eligibility reason token
    -- (`skip_<token>`).
    --
    -- Nullable with no default and no CHECK, like the v18 counts: the writer
    -- always binds a value (0 when nothing was skipped), so NULL marks a row
    -- written before this version and reads as 0. Appended last so these
    -- columns land in the same ordinal position whether the DB was created
    -- fresh at v19 or migrated from v18 via `ALTER TABLE ... ADD COLUMN`
    -- (which always appends). No backfill.
    skip_credential_unusable INTEGER,
    skip_account_parked INTEGER,
    skip_breaker_open INTEGER,
    skip_rate_limited INTEGER,
    skip_capability INTEGER,
    skip_context_window INTEGER,

    -- WALK COUNTS (v20): per client request, how many failed attempts the
    -- request itself caused (a failure scoped to the endpoint or the model),
    -- and how many targets the walk passed over because an earlier failure's
    -- exclusion covered them, one count per exclusion scope
    -- (`excluded_<scope>`).
    --
    -- Nullable with no default and no CHECK, like the v19 counts: the writer
    -- always binds a value (0 included), so NULL marks a row written before
    -- this version and reads as 0. Appended last so these columns land in the
    -- same ordinal position whether the DB was created fresh at v20 or
    -- migrated from v19 via `ALTER TABLE ... ADD COLUMN` (which always
    -- appends). No backfill.
    request_caused_failures INTEGER,
    excluded_endpoint INTEGER,
    excluded_model INTEGER,
    excluded_target INTEGER,
    excluded_probe_run INTEGER,

    -- CACHE WRITES (v21): `cache_write_tokens` is the prompt-cache write
    -- total (NULL = the upstream reported no write usage; 0 = an observed
    -- zero). `cache_write_lifetimes` is the per-lifetime split as a JSON
    -- object keyed by decimal lifetime seconds in ascending numeric order
    -- (key 300 before 3600), zero entries kept as reported; NULL when no
    -- split was reported. Tokens the
    -- split does not cover are an unknown lifetime, derived on read and never
    -- stored; a split summing above the total is stored as reported and the
    -- row is unpriced. Both values come from `cache_writes::cache_write_columns`.
    --
    -- Rows written with these columns leave `cache_write_5m` /
    -- `cache_write_1h` NULL, and older rows have these two NULL, so the two
    -- eras are disjoint and a reader sums them without double counting.
    --
    -- Nullable with no default and no CHECK. Appended last so these columns
    -- land in the same ordinal position whether the DB was created fresh at
    -- v21 or migrated from v20 via `ALTER TABLE ... ADD COLUMN` (which always
    -- appends). No backfill.
    cache_write_tokens INTEGER,
    cache_write_lifetimes TEXT
)";

/// Index over `ts_start` for time-range scans (the dominant query
/// shape for reporting and pruning).
pub const CREATE_TS_START_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS idx_requests_ts_start ON requests (ts_start)";

/// Partial index over `ts_start` holding only the rows that carry a positive
/// cache-write total (v21). Since v24 no statement here reads through it: the
/// per-lifetime write read is answered by [`CREATE_AGG_COVERING_INDEX`].
pub const CREATE_CACHE_WRITE_TS_START_INDEX: &str = concat!(
    "CREATE INDEX IF NOT EXISTS idx_requests_cache_write_ts_start ON requests (ts_start) ",
    "WHERE cache_write_tokens > 0"
);

/// Whether a row carries the forwarded-credential marker: 1, 0, or NULL when
/// `extra` holds no readable marker. `json_extract` fails the whole statement
/// on one malformed value, hence `json_valid`.
///
/// Shared by [`CREATE_AGG_COVERING_INDEX`] and the statements it serves: SQLite
/// reads an indexed expression from the index only where the statement spells
/// it the same way. Changing it needs a migration step that rebuilds the index.
macro_rules! forwarded_marker_expr {
    () => {
        "(CASE WHEN json_valid(extra)
            THEN json_extract(extra, '$.credential_source') END = 'forwarded')"
    };
}

/// Covering index for the grouped read and the windowed aggregates (v24;
/// without its last four entries at v22): `ts_start` first for the window
/// range, then everything the aggregate, error-class, cache-write and timing
/// statements read, so each is answered without visiting the wide table rows;
/// the statements of the client grouping alone read one column it lacks.
/// `extra` is held only as the marker it is read for. Reading one more column
/// silently falls back to a table lookup per row, so tests weld the column set
/// to the statements and check that their programs read no row.
pub const CREATE_AGG_COVERING_INDEX: &str = concat!(
    "\
CREATE INDEX IF NOT EXISTS idx_requests_agg ON requests (
    ts_start, operation,
    model, requested_model, provider, upstream, alias, provider_kind, seat,
    outcome, stream, fallback_count, latency_ms, ttfb_ms,
    input_tokens, output_tokens, reasoning_tokens, cache_read,
    cache_write_5m, cache_write_1h, cache_write_tokens, server_tool_use,
    attempt_count, ",
    forwarded_marker_expr!(),
    ",
    cache_write_lifetimes, resolved_class
)"
);

/// Partial index over the error rows (v22) for the error-class read that
/// decides no credential source, which it covers. The reads that do decide one
/// are answered by [`CREATE_AGG_COVERING_INDEX`].
/// SQLite uses a partial index only when the query's WHERE implies the
/// index's, so the class statements hold this predicate verbatim. They add a
/// condition of their own: requests never sent have rows here and are not
/// errors.
pub const CREATE_ERROR_ROWS_INDEX: &str = "\
CREATE INDEX IF NOT EXISTS idx_requests_errors ON requests (
    ts_start, operation,
    model, requested_model, provider, upstream, alias, provider_kind, seat,
    resolved_class, outcome
) WHERE outcome NOT IN ('ok', 'client_disconnect', 'cancelled')";

/// Partial `(seat, ts_start)` index over the quota-bearing rows (v22), so the
/// latest snapshot of each seat is a seek rather than a scan of the ledger.
/// The predicate is the latest-quota read's eligibility predicate verbatim.
pub const CREATE_QUOTA_SEAT_INDEX: &str = concat!(
    "CREATE INDEX IF NOT EXISTS idx_requests_quota_seat ON requests (seat, ts_start) ",
    "WHERE quota_status IS NOT NULL OR quota_utilization IS NOT NULL"
);

/// DDL for the `capability_learn_events` table (v9).
///
/// RETAINED, unused: superseded by the unified `capability_events` ledger
/// (`CREATE_CAPABILITY_EVENTS_TABLE`). Nothing reads or writes this table any
/// more; whatever rows the migration ladder leaves stay untouched (the
/// v9 -> v10 step empties it on databases that old). It is kept (no DROP
/// migration) because dropping it needs a schema
/// bump, and a newer schema version makes an older binary refuse the database.
///
/// One append-only row per confirmed learned-capability observation. This
/// is NOT a request row: learn events are their own closed shape and must
/// never share the `requests` table (whose rows are treated as requests by
/// every reporting query).
///
/// `capability_key` is the NORMALIZED capability key. `signal_tier`
/// is a closed set whose CHECK tokens mirror the two producer tiers.
/// `remapped` is always 0 by construction but persisted so a replayer can
/// filter defensively. `request_features` is a JSON array TEXT (the in-flight
/// feature set the replayer verifies against). NEVER a body / message / prompt
/// column (log hygiene).
pub const CREATE_CAPABILITY_LEARN_EVENTS_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS capability_learn_events (
    ts               INTEGER NOT NULL,
    state_key        TEXT    NOT NULL,
    capability_key   TEXT    NOT NULL,
    provider_kind    TEXT    NOT NULL,
    signal_tier      TEXT    NOT NULL CHECK (signal_tier IN (
                         'self-identifying',
                         'inferred'
                     )),
    observations     INTEGER NOT NULL,
    upstream_status  INTEGER NOT NULL,
    remapped         INTEGER NOT NULL,
    request_features TEXT    NOT NULL
)";

/// DDL for the `capability_events` table (v13).
///
/// One append-only row per capability admission event -- the versioned,
/// internal contract the warm-rebuild replayer reads on boot. Distinct from the
/// legacy `capability_learn_events` landing pad: this table is the
/// unified ledger across learned negatives, verified/suspect observations,
/// probe-settled clears, and reload/boot tombstones.
///
/// `ts` is epoch-millis. `lane_key` / `capability` are the NORMALIZED keys
/// (a tombstone row carries them empty). `verdict` / `phase` / `source` /
/// `tier` are open-set tokens the replayer parses tolerantly. `tier` is
/// persisted so live-vs-rebuild equivalence can distinguish
/// self-identifying from inferred negatives. `evidence_class` is nullable:
/// it carries the pinned observation tokens and is NULL for rows that have
/// none. `upstream_token` is nullable: the encoded value of an envelope-field
/// verdict (`shape:<token>` / `ceiling:<u32>`), NULL on every other row
/// (see `capability_event::CapabilityEvent`). `catalog_version` /
/// `overlay_revision` stamp the boundary revision a row was written under,
/// so replay can filter defensively and a tombstone can mark the boundary.
/// v17 appends the nullable `provider_kind` (the provider kind the lane
/// egressed through) and `vocab_version` (the persisted-token vocabulary the
/// row was written under; NULL = legacy v1) LAST, so a v17 file differs from a
/// v16 one only by those two trailing columns.
/// NEVER a body / message / prompt column (log hygiene).
///
/// `id` is an explicit `INTEGER PRIMARY KEY` -- an alias for the rowid that
/// SQLite preserves across `VACUUM`. It is the ledger's insertion-order
/// boundary key: the tombstone marks a point on it, the replayer reads only
/// rows after it, and the hygiene prune stays below it. A bare implicit
/// rowid would be renumbered by `VACUUM` and silently break that boundary,
/// so the alias is load-bearing, not cosmetic. The read/prune queries
/// address it through its rowid alias, which resolves to this stable column.
pub const CREATE_CAPABILITY_EVENTS_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS capability_events (
    id               INTEGER PRIMARY KEY,
    ts               INTEGER NOT NULL,
    lane_key         TEXT,
    capability       TEXT,
    verdict          TEXT,
    phase            TEXT,
    source           TEXT,
    tier             TEXT,
    evidence_class   TEXT,
    upstream_token   TEXT,
    catalog_version  INTEGER,
    overlay_revision INTEGER,
    provider_kind    TEXT,
    vocab_version    INTEGER
)";

/// Index over `capability_events.ts` for time-range scans (the dominant
/// query shape for the hygiene prune and the ts-ordered rebuild replay).
pub const CREATE_CAPABILITY_EVENTS_TS_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS idx_capability_events_ts ON capability_events (ts)";

/// DDL for the `ledger_gaps` table (v18).
///
/// Request rows the ledger lost: `cause` names why and `dropped` is how many.
/// Carries counts only, never request content. A time window containing a gap
/// row is incomplete.
///
/// - `queue_full`: the writer's queue was full. One row per writer check that
///   found new drops, `ts_ms` (epoch-millis) being when the writer recorded
///   them. The writer checks after every message, so sustained saturation
///   writes close to one row per processed message.
/// - `write_error`: the insert failed. One row per distinct `ts_start` among
///   the lost rows, written once writing works again, `ts_ms` being that
///   `ts_start`. Losses with the same start share a row while it is pending;
///   one after that row was written adds another.
pub const CREATE_LEDGER_GAPS_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS ledger_gaps (
    ts_ms   INTEGER NOT NULL,
    cause   TEXT    NOT NULL,
    dropped INTEGER NOT NULL
)";

/// Covering index over `ledger_gaps (ts_ms, dropped)` (v18): the windowed gap
/// count and sum, and the retention prune, read the index alone. The table
/// can grow by one row per message under sustained saturation, so an
/// unindexed window read would scan it.
pub const CREATE_LEDGER_GAPS_TS_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS idx_ledger_gaps_ts_ms ON ledger_gaps (ts_ms, dropped)";

/// DDL for the `account_readings` table (v23).
///
/// The highest accepted account-meter reading of each account, window and
/// 5-minute slot, from response headers or the usage poll, or one
/// `no_windows` row for a complete report that the account has none; a slot in
/// which the window reset holds a second row. The writer keeps to that, not a
/// constraint (see `account_reading.rs`). `ts_ms` is when the reading was read (epoch-millis), `account` the account it
/// is for. The window columns are NULL exactly on a `no_windows` row, which
/// the table CHECK enforces. `reset_ms` is NULL when the source reported no
/// reset. Carries no token, header or body.
///
/// A `windows` row also holds the accepted-reading invariants: a length of one
/// second to 31 days, a used fraction in `[0, 1]`, the `short` class exactly
/// for a length of at most one day, and nothing used on an unstarted window.
/// Those CHECKs read NULL (pass) on a `no_windows` row, whose shape the first
/// CHECK already pins.
///
/// The `source`, `report`, `length_class` and `started` CHECK tokens MUST
/// match the `as_str` of the matching enum in `account_reading.rs`. Each
/// column's CHECK stays on that column's own line: the weld test reads it
/// there. `id` is an explicit `INTEGER PRIMARY KEY` so a `VACUUM` never
/// renumbers rows.
pub const CREATE_ACCOUNT_READINGS_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS account_readings (
    id           INTEGER PRIMARY KEY,
    ts_ms        INTEGER NOT NULL,
    account      TEXT    NOT NULL,
    source       TEXT    NOT NULL CHECK (source IN ('response', 'poll')),
    report       TEXT    NOT NULL CHECK (report IN ('windows', 'no_windows')),
    window_secs  INTEGER,
    scope        TEXT,
    length_class TEXT    CHECK (length_class IN ('short', 'long')),
    used         REAL,
    reset_ms     INTEGER,
    started      TEXT    CHECK (started IN ('yes', 'no', 'unknown')),
    CHECK (
        (report = 'windows'
            AND window_secs IS NOT NULL AND length_class IS NOT NULL
            AND used IS NOT NULL AND started IS NOT NULL)
        OR (report = 'no_windows'
            AND window_secs IS NULL AND scope IS NULL AND length_class IS NULL
            AND used IS NULL AND reset_ms IS NULL AND started IS NULL)
    ),
    CHECK (window_secs BETWEEN 1 AND 2678400),
    CHECK (used BETWEEN 0.0 AND 1.0),
    CHECK (length_class = CASE WHEN window_secs <= 86400 THEN 'short' ELSE 'long' END),
    CHECK (started <> 'no' OR used = 0.0)
)";

/// Index over `account_readings.ts_ms` (v23): the retention prune and
/// time-windowed history reads.
pub const CREATE_ACCOUNT_READINGS_TS_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS idx_account_readings_ts_ms ON account_readings (ts_ms)";

/// DDL for the `meta` key/value table. Holds the DB creation timestamp
/// and a human-readable copy of the schema version. Survives migrations.
pub const CREATE_META_TABLE: &str = "\
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
)";

#[cfg(test)]
#[path = "schema_index_tests.rs"]
mod index_tests;
