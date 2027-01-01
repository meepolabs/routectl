# Dashboard manual verification checklist

The dashboard client (`dash_*.js`) is driven in a real headless Chrome by the
browser tests beside it (`page_browser_tests.rs` and its
`page_browser_<topic>_tests.rs` sidecars, run with
`cargo test -p routectl-cli page_browser -- --ignored`). The Rust guards in
`page.rs` scan the concatenated script as TEXT. What neither reaches is
verified BY HAND below, and running it is part of shipping any change to the
transport, render, DOM, or chrome parts.

Serve the page from a local daemon (`routectl serve`, then open the status
port) and work through the sections in order. A run that skips section 2
has not verified the failure that matters most.

## What the browser tests cover

- **The single-flight generation guard** (`dash_30_transport.js`):
  `page_browser_epoch_tests.rs` holds and reorders answers so a late QUERY
  for an old range, an older answer for the same selection, a late answer
  for a view left behind and a late aggregate after a terminal 403 never
  repaint; a held query is neither aborted nor duplicated by the 5 s rounds.
- **Per-pass fault reconciliation** (`dash_40_render.js`):
  `page_browser_states_tests.rs` (an invalid payload errors only its own
  sections while polling continues, a failed refresh keeps the section marked
  stale, a pending selection ends on its answer) and
  `page_browser_verdict_tests.rs` (the verdict and favicon each fault drives).
- **A busy usage database** (`dash_30_transport.js`, `dash_40_render.js`):
  `page_browser_busy_tests.rs` (a short busy spell changes nothing on screen, a
  longer one marks the kept figures stale or stays in the loading form, one
  that lasts past the limit puts its message over the kept figures and
  recovers, a new range or view starts its own count, a 5 s round leaves an
  armed retry alone, Refresh asks once and at once while the message is up
  without putting off the page's own tries, and the real route refusing reads
  while another holds the ledger).
- **Who may ask the usage database, and when** (`dash_30_transport.js`,
  `dash_40_render.js`, `dash_90_chrome.js`): `page_browser_reads_tests.rs` (a
  system clock set back puts off no wait, a late answer for an earlier
  provider, grouping or range changes nothing, a failing status request hides
  the busy message over kept figures once and a good one brings it back, the
  message without figures stays through both, and Refresh stays dimmed and
  keeps the keyboard focus, its ring undimmed, until the read it asked for has
  ended).
- **The words while a read is out or failed** (`dash_40_render.js`,
  `dash_60_tab_overview.js`, `dash_base.css`): `page_browser_stale_tests.rs`
  (kept usage figures say `Stale` once, readably, in their own head; nothing on
  Now or Traffic moves while one usage query fails and recovers; a picked scope
  says `No data` only once its read has ended; the busy message is amber,
  undimmed and between the head and the figures, and goes on a lost connection
  or a change of view; greyed traffic cells on Accounts say since when; Models
  keeps its fold; the technical code of a failed read keeps 4.5:1).
- **The host-owned section boundary** (`dash_40_render.js`):
  `page_browser_host_tests.rs` (a section with no guard of its own gets the
  loading, unavailable, error and recovered states from `viewSection`).
- **Focus, selection and open state across a refresh** (`dash_40_render.js`,
  `dash_50_dom.js`): `page_browser_tests.rs`, `page_browser_locks_tests.rs`
  and `page_browser_sort_tests.rs` keep the focused node, a text selection,
  an open row and disclosure, and page and table scroll;
  `page_browser_now_tests.rs` and `page_browser_accounts_tests.rs` keep a
  selected fix command and each attention item and account row.
- **The changed-value mark, the bar grow and reduced motion**
  (`dash_40_render.js`, `dash_50_dom.js`, `dash_90_chrome.js`):
  `page_browser_motion_tests.rs`.
- **The Accounts tables** (`dash_62_view_accounts.js`):
  `page_browser_accounts_tests.rs` (grouping and names, the login cause and
  focusable fix, windows named from their length with level, reset, age and
  stale mark, a window reported twice as a malformed payload, the poll line
  only when it says something and its raw token as the line's tooltip, the
  drivers, and a row kept across a refresh), with the aligned bar columns in
  `page_browser_layout_tests.rs` and the missing-window dash in
  `page_browser_cases_tests.rs`.
- **The Models list and pane** (`dash_63_view_models.js`,
  `dash_52_list_pane.js`): `page_browser_models_tests.rs` (one list item
  per upstream model with every lane in its pane, worst state first, a
  count per state not ok on the item with every such lane named by a cause
  line or under its count, the word `Restrictions` on a model with a
  restricted capability on any lane, beside its state and across refreshes
  that add and remove it, each lane's capabilities one aligned row each,
  named by their plain label, a learned output limit as its grouped token
  count or `Unusable limit` with its one note only when the cell reports
  `adjust` or `route_away`, a learned `Refused` row's one note saying what
  happens to a request, and none where the panel serves no known
  `refusal_effect`, every learned row's one `Stored, not in use` note in place of
  any other while learning is off and none on a row another tier decides,
  a learned row without force over a seed-withheld flag reading `Withheld
  by default` with one note naming the learned evidence, a plain label set
  as text and only a raw-key name as code,
  badge and Doctor counting raw lanes, one cause line per attention item,
  the muted section of models with no request in seven days and its
  survival of a failed refresh, the first item picked on load, arrow keys
  moving focus only, Enter and Space picking, one tab stop, one
  announcement per pick and none on a refresh, the pane and focused button
  kept across refreshes, a re-order and a view switch, the first model
  shown while the picked one is gone, side by side at 1024 and 1440 px and
  stacked at 720 px and at 200% text, the fade and its reduced-motion
  fallback, key uniqueness, transit wording, the nickname link to scoped
  Traffic, every lane block on one set of columns, one thing per row with
  no comma or chip, focus kept in the list when its item goes, and a held
  Enter or Space picking once).
- **The Doctor view** (`dash_73_tab_doctor.js`):
  `page_browser_doctor_tests.rs` (the same attention items as Now under
  their own ids, the "Needs attention" head's count equal to the tab badge
  while there are active items and a line in words with none, the order of
  the sections and of the report card's rows, a failed read that costs only
  its own row, the checks row in each state, the lane counts' plain words
  with `unknown` read as "not used yet", the model-problem row and the
  capability-write card shown only when they matter, quoted fix commands
  drawn as bare focusable code, and the passed checks grouped by kind with
  a shared sentence shown once).
- **Models that could not load** (`dash_55_attention.js`):
  `page_browser_model_load_tests.rs` (on Now and Doctor, each item's words,
  fix and link to Accounts as the daemon's builder writes them, no link on
  the item or at the top while another model on its account is loaded, the
  amber verdict, long names and a four-model item read in full at 720 px, at
  1440 px and at 200% text, and the longest line at the top wrapped at 720 px
  and readable to its end).
- **A request limit that holds requests back** (`dash_55_attention.js`):
  `page_browser_request_limit_tests.rs` (the item, its fix and the line at
  the top on Now and Doctor, a long model name read in full at 720 px, at
  1440 px and at 200% text, and the link from Now to the "not sent" count of
  the model on Traffic, on the range the page opens with).
- **The problem list and its report** (`dash_74_problems.js`,
  `dash_85_report.js`): `page_browser_problems_tests.rs` (both groups with
  words for every kind, read from the sources, and an unknown kind shown by
  its token; the row of the report card that counts the problems and leads to them,
  with the badges and counts unmoved; the list read only while Doctor is open, with every state of a
  source and none of them touching the rest of the view; the shown report
  equal to its link field by field with the reproduction details on, off and
  too long; an outline that cannot end its code block; the text frozen while
  the row changes or goes; focus in and back, Escape, copying without the
  clipboard, and a copy that settles after another report was opened; the fit at 720, 1024 and 1440 px and at 200% text, light and
  dark; and planted secrets from a request through to the page and the link).
  `page_problems_tests.rs` holds the fields against
  `.github/ISSUE_TEMPLATE/bug_report.yml`. No test opens the link.
- **The Config Models price note** (`dash_72_tab_config.js`):
  `page_browser_config_tests.rs` (one note above the table names the price
  table most prices come from with the payload's date, the refresh command
  and the override key as copyable code; a row names its source only where
  it differs: the other table with its date, `config override`, `derived`, and
  `unknown` for an unpriced field; no table at all claims no date).
- **The address and the views** (`dash_90_chrome.js`):
  `page_browser_url_tests.rs` and `page_browser_views_tests.rs`.
- **Figures read in full at each text size** (`dash_*.css`):
  `page_browser_layout_tests.rs` loads Now, Traffic and Doctor at 720 px,
  at 1440 px and at 1440 px with a 32 px default font, and fails on any text
  a box cuts off, a scroller the keyboard cannot reach, stat labels drawn
  over each other, or a table scroller that is not a focusable region named
  by its table's caption.

## What is NOT covered by any test

1. **A real slow ledger** (`dash_30_transport.js`). The browser tests hold
   answers on the page's clock; nothing automated supersedes a read that is
   slow on the server, which is what section 2 exercises.
2. **The drawn surface** (`dash_50_dom.js`, `dash_90_chrome.js`). The age
   ticker, sparkline and segment drawing, the look of the layout at each
   width (the layout tests catch hidden text, not a poor arrangement), and
   how the fade and pane transitions look. The tests read classes and computed
   styles, never pixels.
3. **The fade reaching its end by itself.** Headless Chrome under virtual
   time renders too few frames for a CSS animation to finish, so the browser
   test dispatches the fade's end; section 4 watches a real one.

One hazard of the multi-part split IS covered mechanically, and belongs here so
nobody re-files it as manual work: two parts declaring the same top-level name.
The parts share one function scope, so the later declaration silently replaces
the earlier one for every caller of both, and the symptom is a tab stuck on its
`invalid_payload` card with a healthy transport and a well-formed payload.
`page.rs`'s `dashboard_script_parts_declare_no_colliding_top_level_names` scans
the concatenation for it.

## 1. Initial load

- Load the page with the browser devtools network panel open. Every request
  must target the daemon's own `/status` family -- **zero external requests**,
  no font, no CDN, no favicon fetch.
- The console must be clean: no errors, no warnings.
- Watch **two full healthy poll rounds**. The poll indicator advances, the
  as_of age resets each round (`Live - 3 s ago`), and no tab enters a stale
  or error state. Every clock time on the page reads 24-hour `HH:MM`, with
  the weekday in front when it is not today; durations read `s`, `min`, `h`.
- Click through all six tabs (Now, Accounts, Traffic, Models, Config,
  Doctor). Each renders content, not an error card.
- Load straight to `#now` AND straight to `#traffic`, then switch between
  the two in **both orders**. Both tabs must render content on every visit.
  The two tabs issue DIFFERENT `/status/query` shapes -- Now bucketed,
  Traffic series-less -- into their own source records, and a payload of one
  shape cannot render the other tab. A tab that shows the
  `invalid_payload` card here while its transport reads live means the two
  reads have been collapsed back onto one record.

## 2. Selection supersession (the WORST uncovered failure)

This is the failure the generation guard exists to prevent, and the reason
this checklist exists. A superseded response that repaints is a valid
same-version envelope, so the source still reads `live`: no error card, no
banner, no retry signal -- silently mislabeled data.

- Throttle the network (devtools "Slow 3G" or a request-level delay) so QUERY
  responses take seconds to resolve.
- On Now, switch **Today -> Week -> Today rapidly**, and while those are
  still in flight also change the group-by and scope to a provider card.
- Let everything settle, then check that the controls, the URL hash, the
  section labels, AND the figures all describe the **FINAL** selection.
- No late response may repaint an earlier selection: a figure that belongs to
  Today under a Week label, or an unscoped total under a provider scope, is
  the bug.
- Repeat on Traffic with its group-by picker.
- Supersede a SLOW read: on a ledger large enough that the All window takes
  most of a second, select All, then pick another window (or, on Traffic, another
  group-by) while that read is still running. The server answers the new QUERY
  `db_busy` until the aborted read lets go of its permit. The panel must stay
  in Loading and fill with the new selection within about a second: no red
  card, no "n/a" tab badge, and no 10 s wait for a backoff retry.

## 3. Hidden-tab and failure recovery

- Switch away from the browser tab for longer than one poll interval, then
  come back. The page must recover to live cadence, and it must NOT have
  accumulated a second timer (verify by watching that the poll indicator
  advances once per interval, not twice).
- Force an unavailable ledger (stop the source of the usage database, or
  point the daemon at a path it cannot read) while the page polls. Expected:
  a source that had rendered keeps its last values, dimmed and marked stale
  (a source that never rendered shows its error card), the head of that
  section reads `Stale: last success at <HH:MM>` in place of its hint and
  nothing moves (Accounts, which has no section for that query, mutes its
  traffic cells, and their tooltip says the same), the verdict line and
  favicon keep the daemon's verdict (a ledger fault is not a routing fault), and
  the data age stays visible rather than the last-good numbers reading as
  current.
- Restore the ledger. Recovery returns to live cadence with no duplicate
  timers and no leftover error card.

## 4. Window and visual truthfulness

- Models, Config, and Doctor must **disable** the range button (dimmed,
  inert) and show `Current state` in the slot beside it, in both themes;
  back on a windowed view the button names the range picked before and its
  list shows it pressed. Now, Accounts and Traffic keep it live; the slot
  reads the request count alone (`43 req`, no span word); in the open list
  hovering a range button says what it covers (`since Monday 00:00 local
  time`); on Accounts it moves the traffic lines only.
- A **sparse series draws gaps as BREAKS, never bridged**: produce traffic
  with an idle stretch in the middle of the window and confirm the sparkline
  and segment charts leave a hole instead of interpolating across it.
- A trend line that is zero throughout (`Served by fallback` with no fallback)
  runs along the tile's bottom edge with no fill.
- Open `#now?scope=<entry>` in a new tab: the `All providers` card shows `-`
  and `not read while scoped` with no share or bar, hovering either reads `not read while
  scoped to one provider` (a model scope alone reads `one model`), and clicking
  the card lifts the scope and fills it in. The card is highlighted only while
  nothing is scoped: a provider scope highlights that provider's card, and
  `#now?model=<name>` alone highlights none.
- Reload on Accounts: every meter grows from empty to its value once, in
  about a quarter second; on Now the meters and provider share bars do the
  same the first time Now is shown. A refresh that moves nothing, and
  switching away and back (even straight back while the bars are still
  growing), leave every bar still.
- Watch two healthy rounds on Accounts: a window's used figure that moved
  flashes and fades back within half a second, a meter slides to its new
  width, and a figure that held does not flash. Switching views flashes nothing.
- Enable the OS reduced-motion preference and reload. Pane transitions, the
  bar grow, the changed-value flash and the meter slide must be suppressed:
  every bar is drawn at its value at once.
- Config's routing-provider table must distinguish all three rate-limit
  states. Serve a config with one provider at `rpm_limit = 0`, one with no
  `rpm_limit`, and one with a positive cap; the rows must read **0 RPM**
  (at attention weight, not faint), **not set here** (faint, its tooltip
  saying a pool or default may apply), and **`<n>` RPM**. A `0` reading as
  "not set here" tells an operator a throttled provider is unrestricted,
  which is the misreport this column exists to prevent; an unset cap reading
  as no cap at all hides one a pool or default still applies.
- Config's default-state card must not contradict the tables under it. Serve
  a config naming ONLY providers -- no aliases, no models -- and confirm the
  "Running on the default configuration" card is ABSENT while the provider
  table renders. Then serve a config naming nothing at all and confirm the
  card IS present. Each operator-authored surface added to this tab has to
  join that card's suppression condition, or the tab tells an operator their
  configuration is not in effect while displaying it.
- Config's version strip sits under the `Config file` head and gives the
  path its own first row, with no label of its own. Serve a config
  from a deeply nested folder (a path longer than the strip at 720 px): at
  720, 1024 and 1440 px the path wraps only right after a path separator
  (a `/`, or a `\` in a Windows path such as `C:\Users\...\config.toml`),
  never inside a folder name, nothing is cut or hidden behind a tooltip,
  and selecting the value and pasting it gives the path exactly. Served
  with no config file the row reads `none (not loaded from a file)`. The
  strip counts aliases and providers as two facts, `Aliases` and
  `Providers`, each a bare figure; no strip value joins two with a comma.
- A disclosure's summary line (Config's `Show the resolved cells`, Doctor's
  passed checks) reads in the accent text ink: in the light theme it is
  readable on the page and on a card, not the lighter accent.
- Config's Pools table heads the members column `Members`. Serve one
  `fill-first` pool and one `sticky-least-loaded` pool: only the fill-first
  row ends its members with a faint `Tried in the order listed`.
- Config's model detail row names where each fact comes from. Serve a config
  with one `anthropic-api` model carrying `context_window`, a
  `[models.X.pricing] output_per_mtok`, and no `max_output_tokens`, plus an
  `openai-compat` model with none of them, with a `prices.json` refreshed into
  the config folder. Above the Models table one note reads `Prices come from
  the refreshed table, dated <the date routectl prices refresh printed>`, then
  `routectl prices refresh` and `[models.X.pricing]` as code chips (Tab
  reaches each; Ctrl+A on one selects it alone). Expand both rows: the first
  reads its window with `(config override)`, output fill `64K (default)`, input
  as a bare figure (no source, no date), output with `(config override)`, and the
  1h write `(derived)`; the second reads `not configured`, `not filled`, and
  `unknown` for every price it has no row for, never `0`. No price row
  repeats the table date. Remove `prices.json` and wait one refresh: the note
  names the table shipped with this release and its date instead, and the
  rows still carry no date. No provider id or host from the table appears.
- The cache read and cache write figures keep an unreported value apart
  from a zero. In a ledger copy, give one model only rows whose provider
  sent no cache fields (`cache_read` and `cache_write_tokens` NULL) and
  another a row that reported `0` for both. On Traffic by model, the first
  row's CACHE READ and CACHE WRITE columns read a faint `-` and the
  second's a faint `0`; scoped to a provider with no
  reported write, the Now WRITE tile reads `-` and its note says no cache
  write was reported. Scoped to a provider with no reported read, whatever it
  wrote, Now's Cache traffic Read figure and Cache hit both read a faint `-`
  with `no cache read reported` under each, and no read line is drawn; hours
  with no reported read are gaps in the line. With only zero reads reported,
  Read is a faint `0` and Cache hit `0%` over `no cache hits yet`.
- Every cost is one estimated dollar figure, never a word. In a ledger
  copy, give one subscription model some rows with a cache write of unknown
  lifetime and some fully priced rows, give another subscription model only
  rows with a reasoning count and no persisted provider kind, and keep a
  priced API-key model. On Traffic by model there is one `Estimated cost`
  column: the first reads `$<n>`, its hover saying `leaves out <count> cache-write
  tokens of unknown lifetime (no price)`; the second reads a faint `-`,
  its hover naming its requests as having no price; the API-key model reads
  `$<n>`. A screen reader reads each figure followed by its hover text.
  Opening the first model's row shows no sentence about unknown-lifetime
  tokens. The Now `Estimated cost` tile, each provider card and each Accounts
  `Estimated cost` cell read the same way, whichever credential the dollars
  came from, and show `some prices missing` beside a dollar figure that leaves
  something out and `no price` beside a `-` that does: no figure has a star and no line under a tile or a table
  explains one. Hover the tile's label and both column heads: each says
  `Estimated at API prices across all credential sources. Actual charges may
  differ.` On the Now tile a second line of that text names what the figure
  leaves out. A provider card has no label: hovering its figure says the same,
  then what the figure leaves out, and a screen reader reads the tile's label
  as the card's description.
- Hints on keyboard focus: Tab to a Now tile label with a hint (`Time to first
  token (p50)`, `Cache hit`, `Estimated cost`), to the red `<n> not sent` line
  under Now's Requests, to `Not sent` in an opened Traffic row, to the Traffic
  heads `Error rate`, `Estimated cost` and `Cache hit`, and to the Accounts
  `Estimated cost` head. A closed Traffic row's `<n> not sent` line is no
  stop. Each shows its hover text in a box just above it (below it
  where the top bar leaves too little room), the Now cost label's with what
  its figure leaves out on a second line, nothing on the page moves, and
  the box stays inside the window at 720 px and at 200% text. Escape closes
  it, leaving the label closes it, and a click with the pointer opens none.
  It stays open, beside its label, across a refresh and while the page
  scrolls.
- Forward a client's own credential through a provider: the
  provider's opened Traffic row lists `Client-provided` under `Cost by
  credential`, with its dollars, or `-` when it has no price, and one line for
  each other source present; the lines add up to the row's cost. A row served
  by configured credentials alone has no such block. Sort Traffic by cost: a
  row whose total is larger sorts after one whose configured credential's
  part alone is larger.
  Open `#traffic?sort=traffic-groups.equivalent.desc`: the address becomes
  `sort=traffic-groups.cost.desc` and the table is sorted by cost. Check
  the faint dash at 4.5:1 in both themes.
- Check the next item at 720, 1024 and 1440 px wide and at 1440 px with
  200% text, in both the dark and the light theme, and once more with the
  OS reduced-motion preference on (no value animates, nothing is lost).
  Every opened row (Traffic, Config) is the same detail panel:
  keys in one fixed-width column on the left, one pair per line, every value
  starting at one left edge in every open panel, a long value wrapping beside
  its key rather than under it, and nothing cut off at the row edge or
  pushing the page sideways. Open two Traffic rows where only one had errors:
  the other leaves its `Errors` block out and its `Latency p99` value starts
  at the same x; the one with errors lists one class per row (`Rate limited`
  with its count, then the next), most frequent first, the counts
  right-aligned in one column. A row with requests whose client disconnected,
  that were cancelled or that were never sent to a provider lists each count on
  its own line under `Not in error rate` (`Not sent`, which says on hover and on
  keyboard focus what it means, then `Client disconnected` and `Cancelled`); a
  row with none leaves the block out. The closed row has the same counts under its Requests figure, one
  line per kind (`3 not sent`, then `1 disconnected` and `2 cancelled`, the first
  in the failure color and the others muted), and only the figure when all are
  zero; Now's Requests tile has the same lines under its error line. Those
  requests count in Requests and not in Error rate, whose header says so on hover; a group with no success and no error reads a faint
  `-` there and sorts last both ways. On Now, the line under Requests says
  `no errors` only when something succeeded and every request was sent, and is
  left out when nothing succeeded or failed. An opened Traffic row lists `TTFT p50`, `TTFT p90`,
  `TTFT p99`, `Latency p50`, `Latency p90` and `Latency p99`, one per line,
  leaving out a percentile never observed, each value with a spaced unit
  (`350 ms`, `1.2 s`); hovering a `TTFT` key shows `over streamed successes`
  and a `Latency` key `over every request sent to a provider, failures included`, and no line
  under the table repeats either. A `No price` block lists each model, then
  one missing dimension per row (`no configuration key` beside one no key
  prices), then `Set in` and the pricing table. A `Cache write` pair shows only
  for written tokens of unknown lifetime, as `<n> of unknown lifetime
  (<share>%)`. The Traffic table's columns are Group, Requests, Estimated
  cost, Error rate, Input, Output, Cache read, Cache write and Cache hit, the
  first three in view at 720 px and at 1440 px with 200% text; each token
  column sorts by its number (a `1.2B` row after a `999K` row ascending)
  with an unreported figure last both ways, and at 1024 and 1440 px the
  whole table fits its card. Open `#traffic?sort=traffic-groups.latency.desc`:
  the address becomes `#traffic` and the table is unsorted.
  On Models every lane block in the pane shares three columns: the entry
  name, each row's name, and its value, so every value starts at one x and
  every count ends at one x; on Traffic
  by alias a glob step such as `via alias claude-sonnet*` adds a faint
  `(matches any model name starting with claude-sonnet)` and a plain step
  adds nothing. The counts and shares of the `Alias chain` block cover only the
  requests that were sent: they and the row's `Not sent` count add up to its
  Requests, and with none sent each step reads `0 req` and no share. On Now,
  hovering the TIME TO FIRST TOKEN (P50) and CACHE HIT
  labels shows how each is computed; the line under TTFT is its p90, under
  SERVED BY FALLBACK its count and total (`0 of 100 req` at 0%), and
  under CACHE HIT nothing while there are hits, `no cache hits yet` at a
  measured 0%, and `no cache read reported` when no request reported one.

## 5. Doctor tab

- With a logged-out seat (one degraded item), the Doctor tab opens on the
  "Needs attention" head followed by `1 degraded` in amber (the figure and
  its state word, no dot), the same number as the tab badge, and no separate
  count card above it; the head reads the same way as on Now. When every
  item shares one state, the rows do not repeat the state word. Findings, when
  there are any, come next, then one card, `Doctor report`, with one fact
  per row, and the problem list last. A finding's fix reads under the label `Fix`, as on Now and
  Accounts. Findings sit under their kind's name (Logins, Prices, ...), in
  the same order as the passed checks' kinds, each kind name set in the
  same size and weight as the passed checks' kind names, with no rule under
  it.
- Add a model on an `oauth://codex#<label>` login that is not stored, with no
  alias naming it, and reload. Within one refresh Now and Doctor list the
  model's name with `Failed to load: this login is not stored`, the login
  command under `Fix` and a link to Accounts; the line at the top of the page
  reads `Degraded` in amber with the same words, never `All routes healthy`.
  Log in with that command: the item turns into its faint recovered line.
- On a healthy daemon the head reads `Needs attention` with no figure, over
  `Nothing needs attention now.`; the card's `Checks` row reads `All <n>
  checks passed`. No `Model problems` row shows while the Models badge is
  empty.
- Opening the `Checks` row (`All <n> checks passed`, or `<n> of <total>
  checks passed` beside findings) shows one closed line per kind (Providers,
  Config, Logins, Prices, Output limits, ...) with its count. Opening Output
  limits shows every check's name on one left edge: a single check as its
  name, then its sentence beside it, no wider than a line of prose; a
  sentence several checks share said once as a muted sub-heading, the model
  names that share it one per row under it (no comma list, no grid beside
  it; on the `dense` case `no default limit` heads its names); no
  warning or failure is listed. Prices is one
  line, `Prices: <n> models checked - See Config`, whose link opens Config
  (where the prices are rows); a failing price check still shows as its own
  finding. Two kinds left
  open stay open across several refreshes.
- Under the report, `Problems since routectl started` says when that was. On
  a fresh daemon it reads `routectl has seen no errors of its own.` and
  `Known limits 0`; with or without rows, the line under the title says what
  the list leaves out. Send a
  Messages request with a web search tool to an `openai-chat` target: within
  one refresh `Known limits` counts 1, stays closed, and opened shows `A
  built-in tool was left out` over
  `openai-compat/non_custom_tool_unrepresentable`. Left open, it stays open
  across refreshes, and no row of the report card counts it. At 720 px the
  table scrolls inside its card and the Report buttons stay at its right edge,
  behind a vertical line; at 1024 px it fits while model names are short, and
  scrolls for a dated one. Tab to the table: its blue
  outline is whole. Stop the daemon: the last list stays, dimmed, under
  `Last read at` and its time, which is not dimmed.
- With a problem in the list, the report card ends with the row `routectl's
  own errors`, `<n> entries since start` (`1 entry since start` for one) and
  `See the list`. Enter on its link scrolls to the list's title, just under the top bar, and focuses it; the address does not change.
  The Doctor badge and the `Needs attention` count do not include it.
- Report opens a window over the page with the focus on its title, which has
  the blue outline when opened by keyboard, and the row's words under it. The
  title, the words,
  the notice about GitHub and both buttons stay in view while the text
  scrolls, also at 200% text. Hovering `Continue to GitHub` shows the address
  the browser would open. Do NOT click it for this check: opening it already
  sends the text. Clear `Include reproduction details`: `Steps to reproduce`
  leaves the text and joins the list `Still to fill in on GitHub`. With an
  outline too long for the link, the notice and `Copy` stand right under the
  option without scrolling, and pasting comes first in that list. Close with Escape
  and with Close: the focus is back on the row's button each time.
- The card's `Lanes since start` row holds three counts, `Reachable`, `Degraded` and `Not
  used yet`, each with its count in a right-aligned figure column (a zero
  faint); hovering the row's name (or a screen reader) gives `from real traffic;
  Doctor sends no test requests`. Right after a restart every lane counts
  under `Not used yet`; a lane whose request succeeds moves to `Reachable`.
  These counts and the checks row are set in
  the page's sans text font, not monospace.
- Every label and column head on all six views reads in sentence case
  (`Error rate`, `Members`, `Fix`, `Placement`), never in capitals and never
  letter-spaced. Monospace appears only on what a reader copies: model ids,
  field paths, fix and remediation commands, config keys, the config path,
  pool and member entry names, and the row heads of the Traffic groups and
  the Config model, alias, provider, pool and capability tables; the Config
  retry classes read in the sans. Every figure (tile values, table numbers,
  usage percents, Doctor counts, the poll line's age) is in the
  sans with digits that line up in columns.

### Capability writes

- On a healthy daemon capability writes are one row of the report card, `No
  failures since start`. Once any counter is not zero a card of its own in
  place of the row shows three separate counters with `a learned verdict may not survive a
  restart`. The Doctor tab shows no capability matrix: what each lane has
  learned is on the Models tab.

## 6. Models tab: a list of models beside one pane

- Serve a pool of several seats and a passthrough entry sending one upstream
  model, plus a model on one entry alone. The Models list shows ONE item per
  upstream id, its state at the end of the line and `<n> lanes` under it;
  the first item is picked on load and the pane beside it is headed by its
  id with `<n> lanes` muted under it. Picking the pooled model lists each
  seat and the passthrough entry as its own block, its entry name on the
  left and one thing per row beside it: `State`, `Model` (one nickname link
  per row), `Account`, then `Changed in transit` with
  `<changed> of <checked>` (or `no requests checked`) and one changed path
  per row with its count right-aligned, then `Capabilities` with one row per
  capability seen so far and one faint `<n> not yet seen` line for the rest
  (its tooltip lists them). No `Refuses` rows: a refusal is its capability's
  row reading `Refused`. The single-entry model's block has all of these too and leaves out
  only the state its item shows. No row holds two values, a chip or a
  comma list.
- Log one seat out and open another lane's breaker on that model: its item
  reads one count per state, worst first (`1 credential unusable`, then
  `1 circuit open`), each in its state colour, and each of the two lanes is
  named by its cause line above the items without picking the model; a lane
  in a state no cause line lists is named under its count. The Models tab
  badge and Doctor's lane figure count both lanes. The picked model stays
  picked across refreshes while its item moves up by severity.
- Keyboard only: Tab reaches the list once, on the picked item; Up, Down,
  Home and End move focus and leave the pane alone; Enter or Space picks,
  once even when held. Focus an item that is not picked and make its model
  disappear from the next refresh: focus moves to the picked item, never to
  the page; with focus outside the list a refresh leaves it there.
  With a screen reader on at 1024 or 1440 px a pick reads `Details for
  <model id>` once, and the 5 s refresh reads nothing. At 720 px, and at
  1440 px with 200% text, the pane sits under the list; a pick scrolls it
  to just under the top bar and moves focus to its heading. A pick fades
  the pane in (about 200 ms); with the OS reduced-motion preference on, the
  new model shows at once.
- Serve a config with two nicknames on ONE upstream of one provider entry and
  a third nickname on a different upstream, against a learned store holding a
  `broken` row for the shared `<provider>#<upstream>` lane and nothing for the
  other. The shared model's lane names each nickname on its own row and its
  `Capabilities` rows show the capability as `Web search` beside `Refused`;
  the other lane has no `Refused` row and no `Refuses` heading on either. A lane with no
  capability cell shows a faint `-` beside `Capabilities`, which a screen
  reader reads as `none`.
- Seed a learned output ceiling (`ceiling:<n>`) on a lane. Hover that
  capability's row: the tooltip ends in `value ceiling:<n>`; a row for a
  capability whose verdict writes no value ends in `value -`. The row reads
  the capability by its plain name and the verdict in plain words
  (`Web search` beside `Refused`, `Extended thinking` beside `Verified`);
  a field key with a plain name (`Output limit`, `Temperature`) shows no
  visible `field` prefix. A field key without one (an override on
  `field:response_format`, say) is named by the key itself, its underscores
  spaced and its `field:` prefix kept (`field:response format`), so it
  still matches the key. Its tooltip starts with the bare capability key, the one
  to copy into `force_supported`, then the verdict token; for a learned
  row `evidence <grade>` follows the tokens, and a learned refusal's
  `value ...` comes after the grade. The pane gives each lane its own
  `Capabilities` rows: one capability per row, the name in one column and
  its words (`Verified`, `Refused`, `Supported by config`, ...) in a second column
  that starts at one left edge. Capabilities with no result yet are not
  rows: one faint `<n> not yet seen` line per lane counts them, its tooltip
  naming them; no comma list, no chip; the refused ones are marked. No row shows an underscore.
- A learned row reads how strong its evidence is, in sentence case. Seed
  one negative seen once on an inferred signal: it reads `Suspected (1
  observation)`. Seed a live F3 negative seen twice: it reads `Possibly
  ignored`. Each has the note `Does not affect routing` directly under its
  words (visible text, not only a
  tooltip), and neither is marked as a capability the lane cannot use. An
  explicit or probe-confirmed refusal reads `Refused`, marked; where the
  panel serves a known `refusal_effect`, one note says what happens to a
  request (its own item below), and otherwise it has none. A confirmed
  positive reads `Verified`. An override on a capability
  that also has a learned suspicion reads `Supported by config` or
  `Unsupported by config` with no note. Check at 720, 1024 and 1440 px, and
  at 1440 px with 200% text, that each note sits directly under its own words,
  clearly nearer to them than to the next row, also beside a name that wraps
  (a long beta flag), and that nothing scrolls sideways.
- An output limit with routing authority reads as the limit. Seed an
  explicit `ceiling:8192` on one lane: its row is named `Output limit` and
  reads `8,192 tokens` (grouped digits, tabular figures), not `Refused`, and
  is not marked; while its action is `adjust` (tooltip), one note under
  it reads `Higher limits are normally lowered to 8,192`. Force one capability
  write to fail (or serve the lane from a loopback address): the tooltip names
  `route_away` and the note reads `May use fallback above 8,192`.
  Seed `ceiling:4096` on another: it reads `4,096 tokens` with its note.
  Seed `ceiling:4095` on a third: it reads `Unusable limit`, with the note
  `May use fallback when a request sets a limit`, and 4095 is not shown as
  the visible limit anywhere on the pane; hovering the row, the tooltip
  still carries the raw stored `value ceiling:4095`. Let the usable and the
  unusable entries lapse (a re-probe is due): the tooltip names `reprobe`,
  and each keeps `8,192 tokens` or `Unusable
  limit` with the note `Due for a re-test` in place of the one it had. A ceiling seen once on an inferred signal reads `Suspected (1
  observation)` with `Does not affect routing`, never a limit. A learned
  temperature drop reads `Temperature` beside `Refused`, with `adjust` in its
  tooltip and the note below; a refused web search keeps `route_away`. A
  limit row never carries two notes. Check at 720 and 1440 px, light and
  dark, and at 1440 px with 200% text: each fact on its own row and nothing
  scrolls sideways.
- A learned `Refused` row says what happens to a request, as visible text in
  the note under it. Seed a temperature refusal on a chat lane and an
  advisor refusal on an Anthropic lane: each reads `Normally removed before
  sending`. Seed
  `field:output_config.effort.xhigh` with `shape:high` on an Anthropic lane:
  `Normally changed before sending`. Seed a web search refusal on the
  Anthropic lane: `May use fallback when requested`. Seed web search, advisor
  and a beta flag on the chat lane, whose requests never carry them: each
  reads `Refused` with no note. Seed a beta flag on an API-key Anthropic lane:
  `Normally removed before sending`; the same flag on an entry with
  `credential = "forwarded"`, and `reasoning_replay:codex` on any lane, read
  `Refused` with no note. Let these refusals lapse: each reads `Due for a
  re-test` (`reprobe` in the tooltip), the ones that had no note included.
  Send a request with a temperature and hold its answer: the note on that row
  goes while the request is in flight; when it is served the row goes too, when
  the client leaves the note is back, and when it is refused again the row reads
  `Normally removed before sending`. Tab through the page: focus passes from the
  list item past these rows, none of them takes it, and the notes are
  readable without hovering. Check at 720, 1024 and 1440 px, light and dark,
  and at 1440 px with 200% text.
- Learning off. Keep the learned rows above (a suspicion seen once, an
  advisory one, a refusal, a verified row, a usable and an unusable output
  limit) and an override on one of their capabilities, then set
  `[capability] enabled = false` and reload the config. Doctor warns
  `Learning is off. Stored entries are not used or updated. Eligible
  requests can still be repaired after rejection, within the per-request
  limit.` On Models each learned row keeps its value (`Suspected (1
  observation)`, `Possibly ignored`, `Refused`, `Verified`, `8,192 tokens`,
  `Unusable limit`) and has exactly one note under it, `Stored, not in
  use`; no `Does not affect routing`, `May use fallback`, `Normally removed`,
  `Normally changed`, `Due for a re-test` or `Higher limits` text shows anywhere on the pane. The one exception is a learned row on a flag the
  shipped seed withholds, below. The overridden row, a Bedrock lane's
  `Withheld by default` rows and a capability whose nicknames disagree get
  no note. With the model picked and its list item focused, turn learning
  back on and reload: the stored notes go, the routing and fallback notes
  return, and the same item stays picked and focused. With learning off and
  an empty learned store, nothing is marked and the `<n> not yet seen`
  count is the same as with learning on. Check at 720 and 1440 px.
- On a Bedrock entry, a beta flag the shipped seed withholds reads
  `Withheld by default`, never `Refused`; once that lane has learned an
  actual refusal of the same flag it reads `Refused` with `Normally removed
  before sending` (learning on).
- A learned row whose evidence has no force over a flag the shipped seed
  withholds still shows the default withhold as its value. On a Bedrock
  lane, seed a suspicion seen once and a live F3 suspicion seen twice of two
  seeded flags, and an explicit refusal of the third. With learning on, each
  suspicion reads `Withheld by default`, marked like the seed-only lane's
  row, with one note `Learned suspicion does not affect routing`; the
  refusal reads `Refused`, marked, with `Normally removed before sending`. Set `[capability] enabled =
  false` and reload: both suspicions read `Withheld by default` with
  `Learned suspicion not in use`, and the refusal reads `Withheld by
  default` with `Learned refusal not in use`. The tooltip of each of these
  default rows says `decided by seed`, never `decided by learned`. A
  suspicion of a non-beta capability on the same lane keeps `Suspected (1
  observation)` with `Does not affect routing` (or `Stored, not in use` with
  learning off). `routectl doctor` names both facts in the same cells:
  `suspected (1 observation)[live] routing unaffected; withheld by
  default[seed]->withhold` with learning on, `refused[live] not in use;
  withheld by default[seed]->withhold` with learning off. Check at 720 and
  1440 px.
- A plain capability name (`Web search`, `Output limit`) is text, not code,
  in the accessibility tree; a beta flag or another key with no plain label
  is shown as its key and set as code.
- A `verified` row on the same lane must not render as a refused row. Seed
  it with a recognized `evidence_class` (for example `schema_parse`): replay
  skips a `verified` row whose class is missing or unrecognized, so a row
  seeded without one never reaches the registry and the check passes
  vacuously.
- Problems come first. Open the breaker on two or more lanes of one provider
  entry with the same last outcome: their rows sit together under ONE cause
  line carrying the needs-attention item's own words (`Circuit open on <n>
  routes, last outcome ...`) and, when the item has one, its fix command,
  with the lane count beside it. A model under that line counts its lane as
  `1 circuit open` with no duration of its own: the line already says
  how long. While the
  attention panel answers unavailable, every item keeps its raw state count
  followed by `for <n> min` in the same words the cause line would use, and the cause
  line reads `cause not available - <key>`, never an error card.
- Once the breaker's cooldown lapses with no request succeeding, the item's
  state reads `1 retrying` (amber, not `OK`), its cause line ends `retrying on
  the next request`, and it stays listed through a failed retry with the same
  age. Only when a request succeeds does the item read `OK` followed by
  `recovered <n> min ago`; a lane that never had a problem shows no recovered
  text.
- Models none of whose lanes' nicknames carried a request in the last seven
  days sit at the end of the list under a muted `No request in the last 7
  days` label. A model with a lane that has a problem, recovered recently,
  or carried a request never moves there. Before the seven-day read first
  answers, nothing moves there. Pick a model in that section, then block
  `/status/query` in devtools for two polls: it stays in the section and
  stays picked, and nothing moves back up.
- Load Models at 1440 px with the seven-day read slow: delay the page's
  fetch of `/status/query` from before the page loads (a scripted browser's
  init script that wraps `fetch`; blocking the request in devtools fails the
  read instead, and the list then draws whole). While it waits, the pane
  beside the list shows the picked model's name over a loading placeholder;
  when it answers the lanes fill the pane with nothing moving. At 720 px the
  pane appears only once the read lands, and picking a model while it waits
  moves only the list's mark.
- Changed in transit reads `<changed> of <checked>` in the pane for a lane
  the wire check sampled and `no requests checked` for one it never did; at
  1024 px on the `passthrough-hop` review case each pane sits beside the
  list with no sideways scroll; a sampled lane lists its changed field
  paths. No wording on the tab says error, loss or rate for transit.
- With a screen reader's button list open on Models, each item is named by
  its upstream id alone (never a `#`-joined lane key); its state and lane
  count are read as its description. On Traffic each row's expand button is
  named `Details for <group>`.
- The Models list sits under the `Model lanes` head; the pane beside it is
  the one card.
- On the `dense` case at 720, 1024 and 1440 px and at 1440 px with 200% text,
  picking every model in turn, no model id, nickname, capability name,
  verdict or changed-field path breaks inside a word (`computer use` wraps at
  most at its space, `claude-sonnet-4-5` stays whole, a Bedrock id moves to a
  new line only after a `.` or `:`, never at a `-`, and a path only after a
  `/` or `_`; at 720 px the longest path wraps that way). The page never
  scrolls sideways.
- Each nickname (in each lane of the pane) is a link:
  regular weight and not underlined at rest, underlined on hover and
  keyboard focus, with the focus ring on focus. With the range on Today,
  following it opens Traffic with the address
  `#traffic?range=last7d&scope=<provider entry>&model=<nickname>`; with any
  other range picked first (Week, say) the link keeps that range. The strip
  reads `Scoped to model <nickname> on provider <provider entry>`, and the
  figures are that nickname's alone. For a pooled nickname each seat lane's
  link scopes to that seat's member entry.
- Keyboard only: Tab to a nickname link and press Enter. Focus lands on the
  strip's heading on Traffic (a screen reader reads the scope), not on the
  Models tab, and stays there through the next refreshes. Tab to the strip's
  `all models and providers` and press Enter: both scopes clear and focus
  lands on the pressed Group by button, never on the page body.

## 7. Models and Accounts tabs: lane state, accounts by pool and the background jobs

- Serve a config with a pool of two `oauth://anthropic#<label>` members,
  one logged in and one never logged in, against a throwaway credentials
  file. Before any request, the never-logged-in seat's lane is a problem row
  at the top of the Models list, its item reading `1 credential unusable`,
  under a cause line led by the seat's name, then its lane count, then
  `Not logged in, for <age>` with the exact
  `routectl login anthropic --label <label>` command, selectable as one unit.
  The lane does not repeat the age the cause line gives. The logged-in seat's
  lane reads `OK`.
- On Accounts each pool is one card around one table, its name with `1 of 2
  usable` beside it, and each member is a row named `<provider entry>
  (<label>)` with its login state (a dot and a word) under the name. No
  seat has a card of its own. The never-logged-in seat reads `unusable`,
  and on their own full-width lines under its row the daemon's sentence
  (`Not logged in, for <age>`) with when it began, then `Fix` and its
  `routectl login anthropic --label <label>` command in a code box Tab
  reaches. Log the seat in (against the same throwaway
  file); within one poll the header reads `2 of 2 usable`, the row reads
  `logged in` and the fix is gone, with no restart. A seat named by two pools
  is listed under each; an API-key or cloud entry is listed under "Not in a
  pool", whose head says `No usage windows` once; each such row reads `-` in
  each window column, with no poll line.
- Each window is a column of the pool's table, headed by its reported
  length and `used` (`5 h used`, `7 days used`; a Codex five-hour window
  reads `5 h`, never `weekly`); `used` is said only there. Each cell holds
  the bar and `<n>%` (no `left`) in a fixed column at the bar's end, every
  bar in a column starting and ending at the same x, and a seat with no
  window of that column shows `-` (a screen reader reads `no <length>
  window`). On its own muted line under the bar is the reset on this browser's clock: `resets <weekday> <HH:MM> (in
  <span>)`, with the date added
  (`resets Thu 26 Nov 03:15 (in 8 days)`) when the reset is six days or more
  away. A window not started reads `not started` and no time. Hovering the
  bar shows `read <age> ago - <source>`; no age is on screen while the
  reading is fresh. The meter is the accent color, amber with `nearly used`
  past 90% and red with `at limit` at 100%. Stop the usage poll (block its
  vendor endpoint) and wait 7 minutes: the window dims, a line under the
  reset reads `read <age> ago - <source>` with a `Stale` mark, and its age
  keeps advancing. On Now each meter shows the same reset on its own line
  under its bar, every bar in a pool card ending at the same edge, and
  `Stale, <age> ago` only once the reading is stale. In the dark theme
  the stale meter's fill is plainly dimmer than a fresh one beside it; in
  the light theme the dim is slighter. A seat with no reading since the
  daemon started says `no reading since restart` on Now and Accounts, never a
  meter at zero, also when `routectl usage` prints an older one: restart the
  daemon to see it. A window the vendor's latest
  complete report left out while it still binds keeps its meter and reads
  `From an earlier report` in the same neutral mark as `Stale`, never
  amber or red.
- A polled seat shows no poll line right after a poll that brought its
  reading: the windows already carry its age. Block the vendor's usage
  endpoint so the next poll fails: the line reads `usage poll failed
  (<reason>) <age> ago - failing for <span>`, and hovering it shows the
  result token (a screen reader reads it with the line). In the
  `five-seat-pool` case the stale seat and the never-read seat show `usage
  poll answered <age> ago, no new reading`, never `read accepted`, with no
  token.
- A pool seat ranked on usage pace (or on windows not yet started, or on an
  account with no usage limits) shows no `Placement` line: on a normal day
  every seat ties there and the line would say nothing. In the
  `paced-pool` case no seat has a placement line. A seat the pool holds
  back or leaves unranked keeps one: `rank <n> of <m> in <pool>` (or `not
  ranked in <pool>`) and the reason in plain words, the raw token in the
  reason's tooltip. In the `five-seat-pool` case `seat-2` reads `little
  room left in a usage window`, `seat-3` `its usage reading is stale` and
  `seat-4` `no reading since restart`; `seat-1` and `seat-5` have no line.
  When every model of a pool holds the seat back the same way, one line
  says it without naming them and a model that differs gets its own line,
  `... in <pool> for <model>`; when some models rank it on pace, each model
  that holds it back gets its own named line. Log one pool seat out:
  within one poll its placement line goes, and its cause line says why. An
  API-key or cloud entry no pool ranks shows no placement line at all,
  never `rank 0`.
- Send a few requests through one pool seat. On Accounts that seat's
  `Requests` and `Estimated cost` columns show its count and `$<n>`, with
  `some prices missing` under a dollar figure that leaves something out and
  `no price` under a `-` that does. A configured seat
  that carried nothing reads `no traffic today` across both, never `0`. Send a
  request through an API-key entry: its row shows its own request count and
  cost; an API-key or cloud entry that carried nothing reads `no traffic
  today`.
  Pick Week: the counts move to this week, while every
  login state, window, reset time and poll line stays exactly as it was.
  Remove a seat from the config and reload: its traffic does not appear as
  a row.
- The "Background jobs" section (`Since restart`) shows the credential
  refresh and usage poll drivers, each `Running` on a daemon with a
  credential store, `never` for the sweep stamps before the first sweep, and
  `0` (not `-`) for the retryable and permanent failure counts. After a
  minute the last sweep age appears and hovering `Last sweep` reads `1 sweep
  since restart`; `Last clean sweep` shows only when it differs from the last
  sweep. On a daemon with no credential store both read `Stopped` in amber.
  Set `[usage] poll = false` and reload: the usage poll reads `Off` with a
  grey dot and no rows under it, also in a config with no login and also after
  the first minute, and the refresh job still reads `Running`.
- Name a login no one has logged in to in an `openai-responses` provider entry
  on the Codex host, with one model on it and no alias, and reload: Now and
  Accounts read `failed to load` for it, in the color an `unusable` login has
  there, and Accounts says under it `not loaded at the last start or reload;
  routectl's log says why`. A login no model names is not listed. On Now and
  Doctor the model's item and the line at the top have a `See Accounts` link.
  With another model loaded on the same login, neither has one. With several
  models failed on that entry, the line at the top counts them with the reason
  in brackets, as in `codex-one: 4 models failed to load (this login is not
  stored)`, without their names, which the item lists.
- The top bar (the status line, then the six tabs) stays at the top of the
  window as a view scrolls, at 720, 1024 and 1440 px and at 1440 px with
  200% text; Tab through a long view and no focused element hides under it.
  The poll indicator (`Live`), Refresh, the request count and the range
  button sit at the right end of the tabs line at every width (720, 1024,
  1440 px and 1440 px with 200% text), never on a line of their own; drag
  the window edge from 1440 px to 720 px and back and they never jump.
  Through the same drag the tabs' spacing and the room before the poll dot
  widen and narrow smoothly, never in a jump: at 720 px the tabs sit tight
  (on the `dense` review case, whose badges fill the line, the poll dot sits
  about 8 px past the last badge); at 1440 px the labels sit about 28 px
  apart; at 1440 px with 200% text they sit as tight as at 720 px.
  The range button names the range (`Today`, `24 h`, `Week`, `7 days`,
  `Month`, `All`) and opens the six ranges under it; picking one closes
  the list and names it on the button. At 720 px the poll label may
  shorten to its dot; hovering the dot shows the full text. If the tabs
  do not fit, the tab strip scrolls sideways and the edge with tabs past
  it fades; a tab reached by keyboard scrolls into view. At
  1024 and 1440 px with default text a short and a long status sentence
  give the bar one height; below 1280 px and at 200% text the status line
  keeps room for a second line, so a two-line sentence replacing `Checking
  routing state` on first load pushes nothing down, and only a sentence
  longer than two lines grows the bar. A `See <view>` link ends the
  sentence's last line, so switching to the view it names does not move
  the tabs. The tabs row shows no scrollbar at any width. Make the daemon
  fail and then recover (stop it, start it): the controls and the bar's
  height do not move in either step.
- Open the range button's list and press Escape: the list closes, focus is
  back on the range button and a screen reader announces it as collapsed.
- Open the range button's list and click a bare spot of the page (not a
  button or a link): the list closes, focus is back on the range button and
  it is announced as collapsed.
- Load each view with the daemon slow to answer (or the browser busy):
  before the first answer the view shows its first section's loading card,
  titled, with no `Loading` line above the view; when the answers land,
  the view's first section stays where it was drawn and the rest of the
  view fills in below it. A section's title over its loading or failure
  card is its answered head, in the same place: `Config file` on Config,
  `Doctor report` on Doctor, `Providers` on Now (over the empty-ledger
  card too). On Traffic, after a grouping with no traffic, a slow new
  grouping shows a short loading card, not the last table's height. On Now, make the accounts panel unavailable and
  hold the traffic query: Providers shows its titled loading card and
  Accounts its failure card under its title, both at once. Stop the daemon
  before the page's first answer: each section's card says it is not
  answering, and no `No data yet` line appears above the view. On Traffic,
  click a range or a grouping while its answer is slow: the section dims,
  no `Loading` line appears, and the grouping picker does not move.
- With both pool seats logged out, the status line at the top reads
  `Broken` in red, then the daemon's sentence naming the empty pool, with
  a `See Accounts` link, and the tab icon is red. With one of two seats out
  it reads `Degraded` in amber, then the sentence naming that seat, with
  an amber icon; with both logged in it reads `Healthy` in green, then `All
  routes healthy`, with no link. Before the first answer it reads `Checking
  routing state` with no state word. Clicking `See Accounts`
  opens Accounts and keeps the selected range in the address; on Accounts
  the status line shows no `See Accounts` link, and it returns when Now is
  opened again.
- With a seat still unusable, block `/status/query` in the browser
  devtools (request blocking; it is fetched apart from the aggregate) and
  wait two polls. The status line still reads the seat sentence:
  only the attention panel moves it, and the blocked source shows its
  failure only on its own sections.
- With a seat logged out, stop the daemon and wait two polls. The status
  line keeps the same sentence, dimmed, followed by `as of <HH:MM> - the
  daemon cannot be reached`; the icon turns grey, even for a broken
  verdict, and no banner repeats it. It never returns to `Checking routing
  state`. Start the daemon again: within a poll the current sentence
  replaces it, the dimming clears and the icon takes that verdict's color
  again.
- With a verdict on the status line, make the aggregate answer `503` by
  wrapping fetch in the devtools console:
  `var f = window.fetch; window.fetch = function (u, o) { return
  String(u).endsWith('/status') ? Promise.resolve(new Response('',
  { status: 503 })) : f(u, o); };`
  and wait a poll: the line reads `as of <HH:MM> - the daemon is overloaded`
  and no banner appears over the view. Reload, then hold the aggregate past
  3.5 s instead (devtools network throttling, or a wrapper that never
  resolves): it reads `as of <HH:MM> - the status request timed out`, again
  with no banner. Then stop the daemon: the note turns to `the daemon cannot
  be reached`. Reload with the daemon stopped: no tab shows an `offline`
  badge, the status line and each view's own status line say it, and the
  view does not move when the daemon comes back.
- The Models tab badge counts the lanes whose state is not `OK`: two
  logged-out seats on one model badge `2`, and a lane that is both logged
  out and breaker-open counts once. On Traffic, scoped to that seat's
  provider entry, the figures are the ledger's for that entry only; Traffic
  carries no live lane state, which is the Models tab's subject.
- Let an attention item clear (log a logged-out seat back in) with the
  pointer resting on the Now list: its row turns into one faint line,
  `<subject> <cause> - recovered <n> min ago`, with no fix and no raw token,
  and nothing above it moves. Active items are rows of one card, divided by
  hairlines; the recovered lines sit at the end of that card. With nothing
  else active the line sits under `Nothing needs attention now.` as one
  block, with no card. It is gone 60 minutes later.
- Pick the `Week` range on Now: the busiest tile reads `Busiest day` and
  names its day as `<day> <month>` (`4 Mar`), never a locale date. The tile
  figures are the only text at the view-title size on Now.
- Select a fix command with the mouse and wait through three polls with
  nothing changing: the selection stays, and Ctrl+C copies the full command.
  The `since <age> ago` text beside it keeps advancing (ages update every
  poll; only the nodes that changed are replaced). If the item recovers
  meanwhile, it turns into its recovered line on the next poll and the
  selection ends.
- At 800 px wide the Models list and pane stack and the page does not
  scroll sideways. A cause line's fix command wraps inside its box instead
  of running out of the list, and a click still selects the whole command.
- The Now glance and Accounts follow the current config. Serve a config
  whose provider entry name differs from its login's vendor (for example
  entry `work` with `credential = "oauth://anthropic#a"` in pool `main`)
  against a ledger copy holding traffic for that seat and for a seat the
  config no longer names. On Now the Accounts glance shows `pool main` with
  one seat, `work (a)`, its login dot (a word only for a problem) and a
  meter per window; on Accounts
  the same seat is the one row under `main`. No glance seat and no Accounts
  row names the retired seat. Drop the entry from the config and reload:
  within one poll the seat is gone from both, and the Traffic figures are
  unchanged.
- Zero counts render faint: `0` in `eligible 0 of 2` and the seat driver's
  zero failure counts, never full brightness and never red.
- In the light theme, faint text (hints, labels, zeros) stays readable on
  both the page background and a card; the faint token clears 4.5:1 on each,
  and on the tinted selected provider card on Now.
- The pressed range button reads in the accent color with an underline;
  hovering another range only shades it, so exactly one range reads as
  selected, in both themes.
- On Traffic and Config, only the sorted column header carries a mark (`^`
  or `v`); the other sortable headers are bare at rest and show a faint
  `^v` while hovered or Tab-focused, without the column shifting. Tab to an
  unsorted header: the focus ring goes round the label and the `^v` hint
  together, never through the hint; a sorted header's `^` or `v` sits inside
  its ring the same way. On a numeric column (Traffic Requests, Estimated cost, ...)
  the mark sits before the label, and the label ends on the same right edge
  as the figures under it, at rest, focused and sorted. The space between
  the mark and the label is the same for the `^v` hint as for a sorted
  `^` or `v`, about a word space (the mark never reads as part of the
  label), at default text and at 200% text. Where the label runs over two
  lines (Traffic by provider at 1024 px, sorted by cost), the mark stands
  beside the first line's words, never nearer the heading on its left.

## UI review cases

The UI review of Now and Accounts runs over the cases below. Each one is a small
config, a seeded ledger and the daemon state the case needs, built by the
panels' own builders in `ui_case_fixtures.rs` (test-only); no real account
or vendor is involved. `page_browser_cases_tests.rs` pins each case's
signature in headless Chrome:

| Case (`ROUTECTL_UI_CASE`) | What it shows |
|---|---|
| `empty` | An empty ledger and no subscription seat: Now reads `No requests yet` with the base URL and `No subscription login in this config.`; Accounts lists the API-key and cloud entries under `Not in a pool`. |
| `one-seat` | One seat alone in pool `main`, with two windows and traffic today. |
| `five-seat-pool` | Five seats in pool `seats`: two carry traffic (one window 95% used), three are idle (a stale reading, a seat never read, a window not started). The three held-back seats each show a placement line with their reason; the other two show none. |
| `paced-pool` | Six seats in pool `seats`, every one ranked on usage pace (two tied first): no placement line on any seat. Four sit on long entry names (hyphenated, snake_case, with no separator, and ending in an underscore), two of them with long labels (`team_research_west`, `northbound_lab`): each wraps inside the account column, breaking after its separators, with the label never alone on a line and never running past the column. Only the seat labelled `(c)` has a 7 day window: the others read `-` in the `7 days used` column. A second pool `standby` holds one short-named seat, `spare (sp)`: its `5 h used` and `7 days used` columns start at the same x as the first pool's. |
| `logged-out` | Two seats in pool `seats`, `seat-b` logged out for 40 min: its plain cause, its login fix and an `account_unusable` item on Now. |
| `key-unusable` | The `logged-out` pool, plus a third logged-out seat `seat-c` whose label holds two spaces in a row (`night  shift`), beside the `empty` case's API-key and cloud entries, the `compat` entry's credential unreadable for 15 min. Models: each logged-out seat's cause line offers its login command as code to copy, the `seat-c` one with both spaces kept; the `compat` line shows `Fix` and the correction in words, with nothing to copy. |
| `named-seats` | Three seats in pool `seats`, two logged out for 40 min. Now, Accounts, Config, Traffic by Seat and the needs-attention items name them alike: `anthropic-laboratory` without its label, which the entry ends in, and `anthropic-lab-west (plant)` with it. At 1440 px each name is one line on Accounts; at 760 px it breaks after a hyphen. |
| `poll-failing` | One seat whose usage poll has failed for 15 min: a `usage_poll_failing` item on Now. |
| `dense` | Every view at daily density. Accounts: five seats in pool `seats` (one on a long hyphenated entry name), each with a 5 h and a 7-day window (one 93% used and held back as low on room, one at 100% with an expired login, one window not started, one revoked with stale readings), a second pool `standby` with one short-named seat, beside eight API-key, cloud and local entries. Models: the pool's upstream on seven lanes (the five seats, the `standby` pool's seat and the `relay` entry that forwards the client's credential) reading 2 unusable, 1 retrying, 4 ok; `seat-1`'s lane changed in transit on 12 paths, most first; learned capabilities on three seats in every verdict. Config: 31 models priced from the shipped table with its date, `glm-5` priced in its own block, derived 1 h writes, two local models unpriced. Doctor: about 100 passes over every section, and warnings and a failure in three sections. Traffic: 10 models on 9 entries (`sonnet` on three seats), each token column ordering them differently, with errors and priced, subscription and unpriced rows. |

### Serving a case to a browser

The review server is an ignored test that serves the released page and one
case's payloads, built at the wall clock on every answer, on a loopback port
the OS picks. It binds `127.0.0.1` only, reads no config folder (the case
config is parsed from text and its ledger lives in a temp dir) and opens no
outbound connection. Its name has no `page_browser` in it, so the browser
test run never starts it. Run it from the repo root, one case at a time:

```
ROUTECTL_UI_CASE=logged-out \
  cargo test -p routectl-cli --lib ui_review_case_server -- --ignored --nocapture
```

It prints the address it serves and keeps serving until killed (Ctrl+C in
its terminal):

```
review case logged-out at http://127.0.0.1:<port>/
```

Browse that address normally:

```
agent-browser --session ui-review open http://127.0.0.1:<port>/#now
agent-browser --session ui-review open http://127.0.0.1:<port>/#accounts
```

Payloads come back unchanged between rounds (only ages move with the
clock), so a changed-value flash is not expected here; section 4 covers it
on a live daemon.

For each case check, on Now and on Accounts:

- Widths 720, 1024 and 1440 px (`agent-browser set viewport <w> 900`), and
  1440 px at 200% text: a browser profile whose `Default/Preferences` sets
  `webkit.webprefs.default_font_size` to 32 (`--profile <dir>`), not page
  zoom.
- Both themes (`agent-browser set media dark`, then `light`).
- Reduced motion (`agent-browser set media dark reduced-motion`): nothing
  animates and nothing is lost.
- The outage: with the page showing the case, block the aggregate
  (`agent-browser network route 'http://127.0.0.1:<port>/status' --abort`;
  or stop the server) and wait two polls. The status line keeps the last
  state word and sentence, dimmed (the word turns from its state color to
  the muted gray), followed by `as of <HH:MM> - the daemon cannot be
  reached`, and no red banner repeats it; at 200% text the sentence stays
  on its own line and the note wraps below it; tab badges keep their
  numbers dimmed, never an amber `stale`; the open view keeps its sections,
  dimmed. Lift the block
  (`agent-browser network unroute`) and the page recovers at its next
  attempt, which the backoff spaces up to 30 s apart (10 s, 20 s, then 30 s
  after each failed round); Refresh stays disabled until then.
  Run it on the `logged-out` case, where the verdict and badges carry a
  problem.

No case carries API-key or cloud traffic: in `empty` those rows read `no
traffic today` like an idle seat. Their own request counts are checked on a
live daemon (section 7).

### Real-state checks on a hermetic daemon

What only a running daemon shows (a login landing, a seat logged out
against a credentials file, the drivers' first sweep) is checked on a
hermetic daemon that cannot reach the network or the operator's config:

```
# one network namespace with only loopback, held by a sleeping process
unshare -rn sh -c 'ip link set lo up; exec sleep infinity' &
HOLDER=$!
enter() { nsenter --preserve-credentials -t "$HOLDER" -U -n "$@"; }
enter curl -sS -m 3 http://1.1.1.1 ; echo "rc=$?"   # must FAIL: positive control

SCRATCH=$(mktemp -d)
mkdir -p "$SCRATCH/routectl"
# write "$SCRATCH/routectl/config.toml": `version = 5`, `[server] host =
# "127.0.0.1"` and a free `port`, a pool of `oauth://anthropic#<label>`
# members and one model on it; no credentials.json means every seat
# starts logged out
cargo build -p routectl-cli     # the binary lands in $CARGO_TARGET_DIR/debug
enter env -u ROUTECTL_CONFIG HOME="$SCRATCH" XDG_CONFIG_HOME="$SCRATCH" \
  XDG_DATA_HOME="$SCRATCH/data" "$CARGO_TARGET_DIR/debug/routectl" serve &
```

The namespace has its own loopback, so the host browser cannot reach the
daemon directly: read it from inside (`enter curl -s
http://127.0.0.1:<port>/status`), or run the browser there (`enter
agent-browser --session hermetic open http://127.0.0.1:<port>/`). Never point a built binary at the real
config folder, and never send anything to the live daemon's port.

Stop it by pid, never by name: find the pid listening on the port
(`enter ss -ltnp`), confirm it is this run with
`tr '\0' '\n' < /proc/<pid>/environ | grep '^XDG_CONFIG_HOME='` naming
`$SCRATCH`, then `kill <pid>`; finally `kill "$HOLDER"` and remove
`$SCRATCH`.
