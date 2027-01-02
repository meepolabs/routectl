# Changelog

All notable changes to routectl. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres
to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Versions 0.3.0 and 0.5.0 were development iterations that never got
standalone release tags; their changes are folded into the 0.4.0 and
0.6.0 entries respectively.

## [Unreleased]

### Added

- **Claude on Bedrock Converse can cite a client's own search results.** A Messages client's `search_result` block now
  goes out as Converse's `searchResult`, in a message and in a tool result, and the citations come back as
  `search_result_location`. Until now AWS refused such a block in a message, and in a tool result the model read it as
  plain data. A tool result that also holds other parts, reports an error, or has another citations setting than the
  first search result sent still goes out as JSON data, which the model reads but cannot cite. When a model refuses the
  block in a tool result, routectl sends the request once more with JSON data, and remembers the refusal when it is one
  it knows. A request with a search result in a message is not sent again. See "Search results a client sends" in
  `docs/PROVIDER-QUIRKS.md`.
- **"Needs attention" names a request limit that keeps holding requests back.** A model is listed as
  `request_limit_reached` when its `rpm_limit` held requests back in at least three of the last five minutes, and held
  back more than it let through. A request counts as held back only when it was not sent to any provider, so one that
  was sent to a fallback model does not count. Until now the page could say "All routes healthy" while nothing got
  through. The item says which provider entry or pool sets the limit, unless the model's accounts have limits from
  more than one place, and links to Traffic. It is on the dashboard, in `/status/attention` (still schema 1) and in
  `routectl doctor`. See "Needs-attention list on `/status/attention`" in `docs/CONFIGURATION.md`.
- **Reasoning from Chat providers on the default dialect is shown.** When a provider left on the default
  `reasoning_dialect` sends `reasoning_content` or `reasoning`, Messages clients now get it as thinking and Responses
  clients as a reasoning item, before the answer, whole and streamed. Text the provider also sends in
  `reasoning_details` is not repeated, unless it comes in a signed entry after the plain text was already streamed. Chat
  clients get the same reply as before. See "Reasoning on the default dialect" in `docs/CONFIGURATION.md`. Breaking for
  Rust users: `openai_compat::dialects::Dialect::apply_response` takes the client's provenance, and `apply_chunk` takes
  a `StreamedReasoning` in place of the index.
- **The log says which part of a streamed reply was lost.** When an event of a Messages stream, or the event that ends
  a Responses stream, has a member of the wrong type, routectl goes on without what it held. It now logs one warning
  per reply and defect with the provider, the event type, the member, and the type expected and found. The warning
  holds no value of the reply, and what the client receives is unchanged. See "Why part of a reply was lost" in
  `docs/LOGGING.md`.
- **Codex's web search works on Claude models.** A Responses client's hosted web search is sent to an
  `anthropic-messages` target, with an API key or a Claude login, as Claude's own search, and each search of the reply
  comes back as one search item in its place between the text, whole and streamed. Until now the tool was left out.
  Codex offers search with nearly every request, so most Codex requests to a Claude model now carry it. **A search
  limited to cached pages, Codex's default outside full access, becomes a live web search on Claude**, which has no
  cached mode; to prevent that, turn search off in Codex or list `web_search` as `unsupported` for the target. Settings
  Claude has none for are left out and counted, the limit to indexed pages among them. The pages Claude cites arrive as
  `url_citation` annotations on the text they support; a whole reply with such text beside a function call now has one
  text part, as in a stream, not one per block. Reasoning Claude wrote after a search is not carried into the next
  request, since by Anthropic's documentation it would be refused without the search. The guide lists the limits. Checked
  once with a Claude login and streamed replies; the rest was tested offline. See "A Codex web search on a Claude
  target" in `docs/CONFIGURATION.md`.
- **A turn Claude paused reaches a Responses client as unfinished.** When Claude stops with `pause_turn`, the reply has
  the status `incomplete` with the reason `pause_turn`, and a stream ends with `response.incomplete`, from every Claude
  provider. It used to read as a completed answer. By its source code, Codex shows the text so far and then stops the
  turn with an error; this has not been seen with a provider. Messages and Chat clients see no change.
- **Claude Code's web search works on OpenAI models.** A Messages client's web search is sent to an `openai-responses`
  target, with an API key or the ChatGPT login, as OpenAI's own search, and the reply comes back as Claude's search
  blocks, whole and streamed. Until now the tool went out in Claude's form and the search was dropped from the reply.
  In a stream a page's title is its address, the limit on searches (`max_uses`) is not sent on the ChatGPT login, and
  citations are left out and counted. A search made this way is left out when the conversation moves to a Claude
  model, which would refuse it. Checked with the ChatGPT login and streamed replies; an API key and whole replies were
  tested offline only. See "A Claude web search on an OpenAI target" in `docs/CONFIGURATION.md`.
- **`web_search_options` of a Chat client works on OpenAI Responses and Claude models.** The option is sent to an
  `openai-responses` or `anthropic-messages` target as that provider's own web search. Until now only an
  `openai-chat` target got it, as it still does, unchanged; everywhere else it was dropped. The model decides
  whether to search, while OpenAI's Chat search models always do. The sources come back as `annotations`, whole and
  streamed. A target without a search answers without it, and one that refuses the search, or answers a 400 or 422
  that routectl does not recognize, is asked again without it. What Claude thinks after a search reaches the client
  as plain `reasoning` text and is not sent back to Claude. Tested offline only: no provider has been asked yet. See
  "A Chat client's `web_search_options`" in `docs/CONFIGURATION.md`.
- **Searches on OpenAI targets appear in the usage counts, Codex's included.** Each finished search of an
  `openai-responses` reply counts under `server_tool_use`, in the usage database and the dashboard, for every client. A
  Messages or Chat client also reads the count in its `usage`; a Responses client's reply is unchanged. Search also
  becomes a proven capability of the model that ran it.
- **The log shows two failures that left no line.** A `/v1/models` request with a forwarded credential that the upstream
  refuses is answered with the local list, and a warning now gives the upstream's status. A request that the front
  proxy passes on and the vendor refuses is logged at the first refusal, then at most once a day while it goes on,
  with the address, the path and the number refused.
- **A warning for `parallel_tool_calls` in `payload_extras` that is not `true` or `false`.** It names the entry and the
  kind of value, at start, on a reload and in `routectl config check`. The value is sent as written, and a client's
  request for one tool call at a time no longer replaces it.
- **The usage database records which kinds of content a request lost, not only how many.** A row whose
  `translation_drops` is above 0 now names them in its `extra` JSON under `translation_kinds.dropped`, as
  routectl's own fixed names and never as content. Older rows are unchanged. `docs/LOGGING.md` has the shape
  and an example query. For Rust users, `ObservationSnapshot` gains `translation_drop_kinds` and `odd_event_kinds`.
- **routectl lists what it got wrong itself.** `GET /status/problems` shows, since the daemon started, the requests that
  ended in an error of routectl's own, the replies it could not read or could not write in the client's format, the
  changes its wire check cannot explain, and what a provider's format has no place for. Each row has a count, times,
  the formats, the model if the shipped price table lists it, and an outline of a request that showed it: its settings,
  tools and message shapes without any of its content. A provider's outages, refusals and cut streams are not listed,
  except a stream that closed right after a part routectl could not read.
  A reply routectl could not read is counted each time under the format that sent it, also when another model then
  answered the request, so a provider that keeps sending such replies shows without reading the log.
  The list is kept in memory, is gone after a restart and writes no log line. See "Problems and known limits on
  `/status/problems`" in `docs/CONFIGURATION.md`.
- **Report a problem from the dashboard.** The Doctor tab lists the problems above in plain words, with "Known limits"
  closed below them and a row of the report above that says how many there are, and each entry has a Report button. It shows
  the whole text of a report and then, on a click, opens the GitHub bug form with it filled in. An outline of the
  request can be left out, and is offered for copying when it is too long for a link. routectl sends nothing by
  itself: the text goes to GitHub when you open the link, and the window says so. See "Report a problem routectl
  listed itself" in `docs/TROUBLESHOOTING.md`.
- **The usage database tells a reply routectl could not write from a stream the provider broke off.** Such a row now
  has `render` as `extra.stream_stage`; until now it had none. For Rust users, `ObservationSnapshot` gains
  `wire_changes`, `last_egress`, `unreadable_replies` and `tried_model` (a `TriedModel`),
  `Error` gains `is_unreadable_reply`, and `routectl_core::wire_check` gains `WireChange` and `WirePattern`.
- **A warning when a Responses provider streams something routectl cannot place.** A tool call or text that arrives only
  at the end of a stream, text that belongs to no open message, and a finished call that names a different call
  each log one warning per reply and are named on the usage row. Replies are unchanged. See "Responses stream
  events that fit no open item" in `docs/LOGGING.md`.
- **`/status/query` splits its estimated cost by the credential each request was served with.** Every group, the
  totals and every series bucket carry `credential_sources`: per source (`managed_login`,
  `configured_credential`, `client_provided` or `unknown`) the `requests` and the `estimated_cost_usd`, which
  is `null` when nothing was priced. The source is what was recorded with the request, not who paid, and
  requests recorded by older versions can read `unknown`. The amounts add up to every priced dollar once, so
  never add `cost_usd` or `equivalent_cost_usd` to them. Costs are now also worked out per source, so requests
  whose cost was withheld because they shared a model, provider, upstream, alias, provider kind and seat with
  a request from another source whose cache-write lifetimes do not add up can now have a price, here and in
  `routectl usage`. Part of `/status/query` schema 7.

- **Usage can be grouped by client.** `routectl usage --by client`, `/status/query` with `group_by: client` and the
  dashboard's Traffic tab show Claude Code, Codex and Other (`claude_code`, `codex_cli` and `other` in the command and
  the JSON). A client routectl does not recognize counts as Other, and so does a request recorded before routectl
  stored the client. This grouping reads more of the usage database than the others, so over a very large history it
  can run out of time on the dashboard. A Traffic read that runs out of time now says that it is retrying and suggests
  a shorter range.
- **The Models tab marks models with active restrictions.** A model shows `Restrictions` beside its state when a
  refusal routectl learned and acts on, or an `unsupported` override you set, keeps a request from getting one of its
  capabilities as asked. Shipped defaults are not counted, so a Bedrock model does not show it for the three beta
  flags withheld there by default; the model's detail pane lists those. Each capability on `/status/models` gains
  `restricted`, and the panel is now schema 3. For Rust users, `routectl_router` gains `dispatch_carries_out`.
- **The dashboard shows cancelled and disconnected requests without opening a row.** Under the Requests figure, on Now
  and on each Traffic row, a line counts the requests whose client disconnected and another the cancelled ones, each
  only when there were any. The error rate still leaves both out.
- **A model one Codex account may not use no longer costs the request, or the next ones.** When Codex answers that a
  model is not supported for the ChatGPT account that asked, routectl now tries the next target, including
  another account on the same endpoint, and tries the refused account last for that model from then on. This
  applies to one account and one model, ends on expiry (`decay_hours`), when the account serves the model, on
  a new login or a restart, and never refuses a request by itself. When another target was called and
  answered with an error, the client gets that error rather than this answer, so a 503 that is worth a retry
  stays visible. It is kept in memory only. `routectl doctor` lists the current ones under `[Model access]`,
  and `doctor --json` gains a `model_access` member. See "A model one Codex account may not use" in `docs/CONFIGURATION.md`.
- **A configured model that could not load is listed under "Needs attention".** When a model cannot load, for example
  because its ChatGPT login is not stored or its key's variable is not set, routectl starts without it, unless an alias
  names it: then the start is refused, as before. Until now the dashboard still said "All routes healthy", and a request
  for the model said it was not configured. Now, Doctor and `routectl doctor` list the model with the reason and the
  fix, and the verdict is degraded. The request gets the same status, error type and code as before, and says "model
  `...` is configured but failed to load; run `routectl doctor` to see why". When the login such a model waits on
  changes, the model loads without a restart. The log and a refused start now tell a login that is not stored from one
  without an account id, and name `credentials.json` when that file cannot be read. The advice for an
  `env://` credential that cannot be read now says to restart routectl, since a reload does not see a variable set
  later. `/status/attention` gains the kind `model_not_loaded` (still schema 1). See "Needs-attention list on
  `/status/attention`" in `docs/CONFIGURATION.md`. Breaking for Rust users: `routectl_core::Error` gains
  `ModelNotLoaded`.
- **Busy accounts now have a usage history.** routectl keeps earlier readings of each subscription account's usage
  limits in its usage database. Until now only readings of the background usage poll were kept, and that poll skips an
  account that is in use, so the busiest accounts had none. Readings from response headers are now kept too: for each
  account and window, the highest reading of every 5 minutes, and a second one when the window reset within them. The
  database format is unchanged.

  **Breaking: `/status/accounts` is now schema 2.** Its `history` counts now cover both kinds of reading, and two of
  them mean something else. `enqueued` counts the accepted readings that were sent to be stored, and leaves out one
  that adds nothing to a reading already sent; it used to count every accepted poll reading. `persisted` counts the
  readings that were stored or that a stored reading already covers; it used to count stored readings only. A script
  that checks `schema_version` must accept 2.

  Breaking for Rust users: `AcceptedReading` has a `source`, and `UsageHandle::try_send_account_readings` returns a
  `Result`: the error is a reading that was not queued, and its `warn` writes the log line.

### Changed

- **The shipped price table is from 2027-01-01.** Models released since 2026-11-09, such as `claude-opus-5-6`,
  `claude-sonnet-5-6`, `gpt-6.2-astra` and `gpt-6.2-sol`, now have a price without a refresh. Models the source no
  longer lists, such as `claude-sonnet-4-5` on Anthropic's API and `gpt-5` on OpenAI's, have no estimated cost,
  past usage included, unless you set `[models.X.pricing]` or a `prices.json` you refreshed earlier still lists them.
  `routectl usage` shows `n/a` for them and the dashboard `-`, never 0.
- **The example config, the setup guides and the hints of `routectl init` name current Claude and GPT models.** The example's Bedrock
  models are Claude Sonnet 5.6 and Haiku 5.5, which take every effort level. Model names that match no alias there now
  go to `codex-fast` (`gpt-6.2-sol`), because not every ChatGPT account has the model behind `codex-deep`.
- **The top of the dashboard's Doctor tab has one order.** It reads from what needs attention through the findings to
  one report card with one fact per row, then the problem list. "Nothing needs attention now." stands where a bare 0
  stood above a count of routectl's own errors, and that count now says that it is of entries since the start. When not
  every check passed, the card says so, for example "31 of 32 checks passed". A failed read now affects only the rows
  that use it.
- **An account has the same name on every dashboard tab.** Now, Accounts, Config, Traffic grouped by Seat and the "Needs
  attention" items, also in `routectl doctor`, leave out the login label when the provider entry equals it or ends in it
  after a `-`, `_` or `.`: `anthropic-home (home)` is now `anthropic-home`. Two accounts never read the same: an entry
  whose own name holds ` (` or starts with a quote mark is shown in quotes, and a name that would read like another row
  of Traffic is left out there, so that row shows its account key. The account key is the tooltip on Accounts and
  Traffic. `/status/accounts`, the pool members of `/status/config` and the `seat` groups of `/status/query` carry the
  name as `display_name`; no schema version changes. See `docs/CONFIGURATION.md`. Breaking for Rust users:
  `routectl_router`'s `PoolMemberCell` gains the public field `display_name`.
- **The two credentials reload lines name the login file, not its folder.** `credentials reload failed` and `credentials
  reloaded from disk` log `file`, the file name, in place of `path`, and the first gives the class of the failure in
  `error`; `routectl doctor` shows the details. When a Cloud Code project id cannot be stored or cleared because of the
  login file, the log says so without the path.
- **A suggestion in a config error is always a name routectl accepts there.** An error of a layout routectl does not
  know shows its line and column, when it has them, and "the config file could not be parsed".
- **`ROUTECTL_LOG_REDACT_PROMPTS=1` covers more fields.** Traced bodies also hide stop sequences, `safety_identifier`,
  the content of an embedded MCP resource, and file names and data URIs in more of the forms they come in. See
  "Redaction" in `docs/LOGGING.md`.
- **The warning about a config file others can read covers extras.** On a config reload it also appears when a
  credential-named key stands in `header_extras` or `payload_extras`.
- **`config show` prints a `file://` reference as written only when it has an absolute path.** Any other prints as
  `file://[REDACTED]`.
- **Logged upstream errors also hide a URL password in which a `?` or `#` stands.** The request id in such an error is
  scrubbed for credentials and then shown by the same rule as the error's type and code. `docs/LOGGING.md` names known
  limits of the scrub.
- Wire Watch leaves out an upstream error excerpt that holds a key of the run in percent- or JSON-escaped form and
  checks the text a damaged `run.json` is refused with, and its report logs refused inputs by a fixed word. Captured
  fixtures leave out the values of `anthropic-ratelimit-unified-*` and `x-openai-internal-codex-residency`, and
  `capture-rejection.sh` refuses a body that holds a redaction marker.
- **routectl's own delay on a large request is about half of what it was.** The program is now built for speed instead of
  small size. A Claude request of 200,000 tokens and 109 messages now reaches the provider 6.7 ms after the client sends
  it, down from 13.9 ms, measured with a stand-in provider on the same machine. A request of 40,000 tokens took 2.5 ms
  instead of 4.7, and one of 500,000 tokens 13.3 ms instead of 26.9. The time the provider itself takes is unchanged.
  The program is larger: 34.1 MB instead of 24.7 MB on Linux x86_64. The download grows by the same amount, because the
  released binaries are not compressed.
- **Responses clients are shown the reasoning of models on the `deepseek` and `vllm` dialects.** It arrives as a
  reasoning item before the answer, whole and streamed; until now it was left out. By default the next request to the
  provider is the same as before. With `history_reasoning = "preserve"` on the model, that reasoning now goes back as
  `reasoning_content` on the assistant turn it belongs to. A reasoning item in the history of a Responses client no
  longer leaves an empty assistant turn behind when its reasoning is stripped. Chat clients get the same reply as before.
- **Breaking: latency leaves out requests that were not sent to a provider.** A request routectl held back or refused
  ends almost at once, so it made a provider look faster than it is. The latency in an opened Traffic row, the
  `latency_*` figures of `/status/query` (now schema 10) and the end-to-end line of `routectl usage --detail` are now
  read over every request that was sent, failures included. **The figures of past days can rise**, because they are read
  from the same recorded requests. When nothing was sent there is no latency figure. Time to first token and throughput
  are unchanged. A script that reads `/status/query` must accept `schema_version` 10 and a `latency_*` figure that is
  `null` for a set with requests in it.
- **The steps of an alias chain count only requests that were sent.** In an opened Traffic row grouped by alias, the
  counts and shares of the Alias chain leave out the requests routectl did not send to a provider. **The figures of past
  days can change**, because they are read from the same recorded requests: a step used to count the requests held back
  or refused before they were sent, too, so its share could read as answers the model never gave. Those requests stay in
  the row under "Not in error rate". On `/status/query`, since schema 9, `steps`, `off_chain` and `not_dispatched` leave
  them out as well, so with the group's `not_sent_total` they sum to its `requests`. "Not sent" now comes ahead of
  "disconnected" and "cancelled" on Now and Traffic, directly under the errors where those are listed. For Rust users:
  `QueryGroup::requests_by_model` counts sent requests only.
- **The "Needs attention" item for models that could not load is easier to follow.** It links to Accounts only while
  Accounts shows that account as "failed to load". When another model on the same login did load, Accounts says nothing
  about the failure, so the item and the line at the top have no link, and `target` in `/status/attention` is null
  (still schema 1). When several models of one provider entry failed, the line at the top gives their number with the
  reason in brackets, as in `codex-one: 4 models failed to load (this login is not stored)`, and leaves their names to
  the item.
- **An error caused by a stored login says where to look.** When a login is missing, cannot be read or renewed, was
  refused, or is set aside, the error your harness shows now ends with ``run `routectl doctor` to see why``, whole and
  streamed, for Chat, Messages and Responses clients and for token counts. The status, the error type and the code are
  unchanged. An error from an API key, an environment variable, a key file or AWS signing does not carry the words, and
  neither does a provider's own 401. Breaking for Rust users: `Error` has a new variant `StoredLogin`, and
  `Error::LocallyUnavailable` a new field `stored_login`.
- **"Needs attention" says at once that a login cannot be renewed, and why.** When the renewal of a stored login fails,
  for a request or for the background check and for every login provider, the dashboard and `routectl doctor` list it
  right away with the reason: no answer from the provider's login server, no renewal by it, a refused login, a
  credentials file another routectl process has locked, one that cannot be written, one that cannot be read or is open to
  other users, or a damaged one. Until now doctor could say "All routes healthy" for up to a minute, and for good for
  providers the background check does not cover.
  The advice follows the reason, so an outage or a locked file no longer tells you to sign in again. A login whose
  renewal failed while routectl started is no longer shown as "Credential cannot be read". The item goes when the
  login is renewed, signed in again or logged out. The same cause and advice are in `/status/accounts`, and the advice
  in `/status/health` and `/status/doctor`. For scripts: the word in `refresh_failing (...)` of `raw_token` is now
  `network`, `token_endpoint`, `refresh_expired`, `credentials_locked`, `credentials_file`, `credentials_damaged` or
  `credentials_unreadable`, in place of `transient`, `transient_access_expired`, `revoked` and `not_logged_in`. For Rust users:
  `OAuthStore::renewal_failures` is new, and `RefreshFailures` in `server::seat_driver` is gone. See "Needs-attention
  list on `/status/attention`" in `docs/CONFIGURATION.md`.
- **Requests routectl did not send to a provider no longer count as errors.** These are the ones it held back (a rate
  limit, an open circuit, an unusable login), refused, for instance because no format could carry them, or could not
  prepare. They have a count of their own, "not sent", in red under the Requests figure on Now and Traffic, under the
  table of `routectl usage`, and as `not_sent_total` in `/status/usage` (since schema 9) and `/status/query` (since
  schema 8). A request that was sent and then failed is still an error. **Error rates of past days can drop**, because
  they are read from the same recorded requests; a request that an older version refused itself and recorded as failed
  stays an error. Now says "no errors" only when every request was sent. An opened Traffic row lists the not sent,
  disconnected and cancelled requests under "Not in error rate", and no longer shows an error class for a request that
  was not sent. On Now and in an opened row, "not sent" explains itself on hover and on keyboard focus. In the Alias
  chain, "not dispatched" now reads "no provider recorded"; the field `not_dispatched` keeps its name. Wire Watch marks
  such requests `request-not-sent`. For Rust users: `AggRow` and `QueryMetrics` gain `not_sent_total`.
- **Commit checks that compile run only where they count.** The clippy, lean-build and rustdoc commit hooks are skipped
  on a `wt-*` branch and for a commit that only adds or edits `*.md` in the repo root or under `docs/`, and each prints
  a line saying so. The pre-push gate now also tests the reduced-feature lanes, as CI does. See "When the compiling
  checks run" in `docs/DEVELOPMENT.md`.
- **Anthropic's own tools from a Chat or Responses client no longer reach Claude.** A tool such as `bash_20250124` that
  such a client declares is left out on `anthropic-messages` targets, Bedrock Mantle included, and on Bedrock Invoke, as
  Bedrock Converse already did. It used to be sent as written. Requests from Messages clients are unchanged, and a web
  search that routectl converts for Claude is still sent.
- **For Rust users: a whole Responses reply lists its message items.** `ResponsesEnvelope::message_items` names each
  item with its id and parts, and `message_part` is no longer set on such a reply. In `ResponsesItemMembers`, the
  members of a message item without an id, with a repeated one, or with one over 256 bytes are in `message_by_ordinal`;
  `message_members` reads both.
- **Breaking: a key that does not exist in `[retry]` is refused.** Such a key used to load and leave the default in
  effect; every other table with a fixed set of keys already refused one. The refusal names the table and, when the key
  is made of lower-case letters and `_` (at most 40 characters), the key, never the value. It applies at startup and to
  every config command; a refused reload keeps the previous config serving. Before you update, check the keys of your
  `[retry]` table against `docs/CONFIGURATION.md`, because the daemon does not start with an unknown one. The open
  tables (`payload_extras`, `header_extras`, and the names you give to entries) stay open.
- **`config set`, `init` and `provider add` report a config that does not parse as `config check` does.** They name the
  line, the table and the valid keys, and show no value from the file.
- **A config value of the wrong type gets the same message in every table.** The message names the key when it looks
  like a setting name or is one. Otherwise it names the built-in table, when there is one, and says that the key is not
  shown, in case it is a secret; for a line without a key it names the table alone. A wrong value under `[aliases]`, or
  a number, boolean or array for a setting that takes one word from a list, used to give only the line and column. The
  warning `config reload failed; keeping previous config` carries the same text, so its `reasons` is 2 instead of 1 for
  those errors.
- **`config show` prints an `oauth://` reference only when it is well formed and names a known login provider.** Any
  other one is shown as `oauth://[REDACTED]`.
- **With prompt redaction on, the log gives the length of a provider's error text.** With
  `ROUTECTL_LOG_REDACT_PROMPTS=1`, a line about an error a provider reports keeps its type, code, field and status and
  shows the message as `<redacted len=N>`, also for a body that is not JSON. The setting no longer changes replies: a
  long Bedrock 400 used to include the provider's message in the reply with the setting on, and now gives the same reply
  as without it, `upstream error (HTTP 400)`. To read that message, look at the log with the setting off. See
  "Redaction" in `docs/LOGGING.md`.
- **With prompt redaction on, traces give the length of a file's name.** This covers the `filename` of a Chat `file` and
  a Responses `input_file` block, the names Gemini and `document_url` blocks carry, and the names and attributes of the
  files a file search found. File ids, media types and formats stay visible.
- **Turning thinking off now reaches OpenAI-format providers.** When a client turns thinking off (an effort of `none`,
  disabled thinking, or a budget of zero), routectl sends `reasoning_effort: "none"` to an `openai-chat` target and
  `reasoning: {"effort": "none"}` to an `openai-responses` one, the ChatGPT login and Bedrock Mantle included. Until now
  the setting was left out, so a reasoning model thought at its default level. Nothing goes out beside that `none`: a
  `summary` or `context` of the client's is left out, as before. A client that says nothing about thinking still sends
  nothing, and a Chat model whose `reasoning_dialect` is not `openai` keeps its own way.
  - A model that refuses `none` is asked again with the lowest level it lists, or without the setting when it refuses
    the setting. That costs one extra call once per provider entry and upstream model, and on every such turn for a
    server on this machine.
  - A refusal in words routectl does not know costs one extra call on every such turn: the request is sent again without
    the setting, nothing is remembered, and a warning names the setting once per provider entry and model.
  - See "Thinking turned off on an OpenAI-format provider" in `docs/CONFIGURATION.md`.
- **Plain reasoning in the history no longer goes to a Chat provider on the default dialect.** This applies to Messages
  and Responses clients and to all unsigned reasoning text in their history, wherever it came from. A provider that
  takes no reasoning in a message used to refuse such a request. For a model that wants its reasoning back, set
  `history_reasoning = "preserve"`. A turn with signed, encrypted or summary reasoning goes out as before, and so does a
  Chat client's history.
- **Only calls that were sent to a provider count as attempts.** When a model cannot take a request, because its format
  has no place for a tool or an image, or its credential cannot be read, routectl sends it nothing. That no longer adds
  to `attempt_count` in the usage database and in the `request finished` log line, or to `attempts` in the `walk summary`
  line. A failed connection and a timeout still count. A request for which nothing was sent to any provider is now
  recorded as `gate_blocked` with 0 attempts, not as `upstream_error`; `error_class` and `resolved_class` still name the
  cause. `routectl usage` and the dashboard count it as not sent (see above) and no longer say which credential it was
  served with: a request on an API key then shows under `(unattributed)` when grouped by seat, and no longer on that
  key's account in the Accounts tab. Requests already recorded stay as they are. For Rust users,
  `DispatchMeta::attempt_count` follows the same rule.
- **A reply routectl refuses moves on to the next model.** When a provider answers with something routectl cannot read, a
  body that is not JSON or a member of the wrong type, the next model of the chain answers, as long as nothing has
  reached the client. The same model is not asked again, and its circuit breaker does not count it. Until now a whole
  reply of this kind ended the request on most provider formats, and on the others it was retried and counted as a
  network failure. A whole reply that was cut off is now a network failure on every format: retried, answered by the
  next model and counted by the breaker. On a token count a refused reply moves on, and a cut one still ends the count,
  now counted by the breaker. The log keeps the reason, the usage database and `/status/usage` call the failure
  `refused-reply`, and a request with a single target gets the error it got before. When every model of a chain failed,
  the client gets the error that says the most about the request, as for any other failure. See "A reply routectl
  refuses" in `docs/CONFIGURATION.md`. For Rust users, `FailureClass` gains `RefusedReply` and `Error` gains
  `is_refused_reply` and `upstream_cut_after_refusal`.
- **Streamed replies are read by another library, and two cases end differently.** This applies to every provider format
  that streams text events; Bedrock's own formats are unchanged. A byte order mark at the start of a stream is skipped.
  - Bytes that are not UTF-8 end a streamed reply with an error at once, where routectl used to wait for the provider to
    close the stream. If the connection then also breaks, the reply counts as unreadable and not as cut, so it does not
    count against the provider's circuit breaker.
  - A stream from an Anthropic, Responses or Gemini provider whose lines end in bare carriage returns only is now read
    in full. It used to end in an error, because its closing event was never read.
- **The log says why a reply was refused, and no longer quotes it.** The warning for a stream that failed after it
  started now has a `kind` (a refused chunk, a cut connection, an error the provider reported, or another cause) and,
  for a refused chunk, a `reason`: the member and what was wrong with it, such as
  `choices[0].index: expected u32, found string`. Where only the part of a reply that holds the member is known, the
  path ends in `*`. The error for a whole reply uses the same words; it could quote a value of the reply before. A
  stream refused at its first chunk logs the reason too, also with fallback off, where it could end without a line.
  What a client receives is unchanged. See "Why a reply was refused" in `docs/LOGGING.md`. For Rust users,
  `Error::Streaming` and `Error::NormalizeResponse` now carry a `ReplyFault`, which derefs to the text.
- **Codex seat requests now present Codex CLI 0.180.0 (was 0.177.1).** By default, requests from an `oauth://codex`
  seat send `codex_cli_rs/0.180.0` in the User-Agent and `0.180.0` in the `version` header, and Codex login and refresh
  send the same User-Agent. A configured `codex_version` still changes all of them; `user_agent` and `header_extras`
  still override their headers on that provider's requests. See `codex_version` in `docs/CONFIGURATION.md`.
- **A `payload_extras` value the provider refuses is handled like a client's setting.** A refused field is left out,
  the request is sent again once, and the refusal is remembered for that provider entry and model, also across a
  restart, until `decay_hours` have passed. This holds on every format but `bedrock-converse` and `gemini`, and for
  every client format. Before, it was taken back on every request at the cost of an extra call. **On
  `openai-responses`, and for a client of another format on each of these formats, the client got the provider's error
  before; such a request is now served without the setting.** Several refused settings in one request are each
  handled. A refused value of a known field, or a list with a refused entry, is taken back per request and not
  remembered, now on `openai-responses` too; a refused effort level is replaced and remembered. One warning names the
  setting, never its value. `force_supported` still sends it every time and `routectl capability purge` lifts the
  memory. **On `openai-chat`, `parallel_tool_calls` from `payload_extras` now follows the same rule**; when it had
  replaced a client's request for one call at a time, leaving it out no longer raises the count of lossy repairs. For
  Rust users, in `routectl_providers::openai_compat` `chat_carries_client_choice` and `take_client_choice` are now
  `chat_carries_parallel_choice` and `take_parallel_choice`. See "payload_extras merge" in `docs/CONFIGURATION.md`.
- **A web search offered beside other tools no longer moves a request.** Codex offers search on every request. When a
  provider refuses the search in words routectl knows, routectl now asks the same provider again without it. The
  refusal is remembered once that succeeds, and the search is left out for that model from then on. Before, the
  request went to the next model, and so did every later one. **The same provider is also asked again after a 400 or
  422 that routectl does not recognize at all**, but then nothing is remembered, because it may be about something
  else: a provider without a search then refuses one request on every turn, and an unrelated error, such as Claude's
  for a prompt that is too long, costs one more request. To save the refused request, list `web_search`, or the name
  the client gives the tool, as `unsupported` for the provider. **`unsupported = ["web_search"]` changes meaning for
  these requests**: the search is left out and the provider keeps its place. It still skips the provider for a request
  that requires search or whose only tool is search. `essential = ["web_search"]` keeps the old behavior after a
  refusal. See "Per-provider capability filter" in `docs/CONFIGURATION.md`.
- **A request whose only tool is web search prefers providers that are sent it.** Current Claude Code versions are
  reported to ask for a search this way. A provider whose format has no search tool is now tried after those that
  have one. When none has, the request is served without a search, as before.
- **`routectl test` follows aliases as a request does.** When a model of the chain cannot be set up and another one
  answers, a note names the broken one and the command succeeds. It fails when no model of the chain can be set up,
  also for nested, glob and `default` targets. The hint after `routectl login` no longer suggests an alias that
  cannot reach the account.
- **The log names a provider that cannot be reached by its address and the reason.** For example `could not reach
  https://api.anthropic.com/v1/messages (provider: anthropic): connection refused`. A path written in `base_url` shows
  as `[redacted]`, and what follows a `?` is left out. Token counts now say it too. Lines about a proxied tunnel show
  the target's host name alone. Replies are unchanged. For Rust users, `routectl_core::Error` gains `unreachable` and
  `unreachable_detail`.
- **Paths in the wire check's warnings show more keys as `*`.** Keys that you, your users or a tool choose now show as
  `*` in more places: below `tags`, `labels`, `env`, `attributes` or `logit_bias`, for example, in a tool's own output,
  and below any key that is masked itself. In a tool's or an answer's schema only the words of JSON Schema show. A plain
  name below a setting routectl does not know still shows. The same paths appear in `routectl_edit_rejected` warnings
  and on `/status/health`. If you search the log for such a path, adapt the search. See `docs/LOGGING.md` for the list.
- **Breaking for Rust users: the effort marker on a request is replaced by the target's egress.**
  `routectl_providers::anthropic_api::egress_composes_anthropic_effort` is removed, and
  `routectl_core::RoutectlInternal.composes_anthropic_effort` is now `egress`, an `Option<EgressKind>`. Ask
  `routectl_providers::effort::egress_effort` for the effort a target's body carries.
- **The wire-watch report keeps two results apart, and its files have new schemas.** COMPLETE or INCOMPLETE says
  whether the run itself worked. A wire check that did not finish is a `FINDING` that names its cause, and where a
  check ran so is a request that failed at the client, its reply cut off included, or a session with no answered
  request, on translated and untranslated routes alike. A provider's refusal of the login, the permission or the
  model still decides the cell first. A lane reads `clean` only when every cell is covered and none has a finding
  of any kind; with findings that are not new it reads `no-new-findings`. The report also shows failed attempts,
  edited case files and lane configs, and planned cells that have no record and that `--only` did not leave out,
  which make the run INCOMPLETE. `cells.jsonl` is schema `routectl-wire-watch-cells/3` and `run.json` is schema
  `routectl-wire-watch-run/3`; the earlier schemas still load, and the report says what they could not record. See
  `scripts/wire_watch/README.md`.
- **A setting refused a second time is adjusted again.** When a provider refuses an output limit, effort level or
  thinking type that routectl had already changed, and names another value, routectl now retries with that value
  instead of returning the error. The new value replaces the learned one once the provider accepts it or goes on to
  refuse a different setting. An output limit below 4096 serves that request only.
- **An output limit or thinking budget below the provider's minimum is raised to it.** When the refusal names the
  minimum in a known form, routectl retries there instead of returning the error: output limits on OpenAI Chat, OpenAI
  Responses and Bedrock Converse, up to the model's `max_output_tokens` (64000 when none is set); thinking budgets on
  the Anthropic API, Bedrock Invoke and Bedrock Converse, only below the output limit. Nothing is learned, so such a
  request costs an extra call each time, and a raised value can cost more than the one the client sent.
- **A temperature out of range is moved to the nearest allowed value.** This applies to `openai-chat` providers, Bedrock
  Mantle excepted, whose refusal names the range in one of two known forms. Nothing is learned from it.
- **A model that refused a setting routectl can remove or change keeps its place.** After a refusal of, for example,
  `temperature`, an output limit, an effort level or a thinking type, later requests that carry the setting still go
  to that model first, without the setting or with the value it accepts, instead of moving to the next model in the
  chain. A refusal of something the request depends on, such as a search it requires, still moves it, and so does a
  setting routectl will not repair before sending. See "Which learned refusals change the order of a chain" in
  `docs/CONFIGURATION.md`.
- **routectl forgets what it learned about a provider entry when the entry gets another address.** Refused features,
  removed or changed settings, learned limits and purged beta defaults end when `base_url`, or the `region` of its
  `cloud`, changes, on a config reload and when the config was edited while routectl was stopped. Pointing the
  entry back starts fresh too. A new credential, or another spelling of the same address, keeps everything. Requests in
  flight during such a reload teach nothing. The usage database recognizes an address by a digest and never holds
  the address itself.
- **Doctor and the Models tab say when a refused setting is adjusted.** For a setting that routectl removes or changes
  while the model keeps its place, the action is now `adjust`; `route_away` stays where the request still moves to
  another model. An output limit that will be applied reads "Higher limits are normally lowered to 8,192".
  On the Models tab a line under a "Refused" row says what happens to a request: "Normally removed before sending",
  "Normally changed before sending" or "May use fallback when requested". It shows only where routectl can tell, and
  `/status/models` carries it as the new cell field `refusal_effect`. A refusal that has expired and that no request
  is testing reads "Due for a re-test" instead, an output limit included.
  `routectl doctor` without a running daemon says what a start would do. Schema versions: doctor 35, health 10,
  models 2.
- **A rate limit that a fallback handled is one INFO line in the log.** When a provider answers 429 and a later
  target serves the request, routectl writes one `fallback to next` line with `status=429` for each refused target,
  instead of two or more warnings for each. If the request fails, or the client leaves, every refused attempt is
  still a warning with its reason. With `ROUTECTL_LOG=warn` a 429 that a fallback handled is no longer shown. The
  Anthropic beta context warning now appears only for status 400, and the warnings about system turns skip 429.
- **A prompt-cache write that nothing read no longer warns each time.** It is now a DEBUG line. When 20 of them fall
  within an hour for one provider and model, one `cache_auto_outcome` warning gives their number, tokens and time
  span, at most once in 24 hours.
- **Span close lines are off by default.** The `close time.busy=... time.idle=...` lines are written only when
  `ROUTECTL_LOG` lets some target log at DEBUG or finer; the logging guide (`docs/LOGGING.md`) shows how. The
  `request finished` line still gives a request's result and total time.
- **A request that fails before routectl records it has its own log line.** A body that is not valid JSON or is too
  large, a wrong content type, an unknown path or a wrong method now gives one INFO line, `request refused`, with
  the status and the time. A request that ends with no answer gives a line that says so. The read-only status
  routes write neither.
- **A model server on this machine gets refused fields repaired too.** When a provider at a loopback address such as
  `127.0.0.1` or `localhost` refuses a request field, routectl now retries once within the request, without the
  field or with a value the server accepts, as it does for remote providers. The refusal is not remembered, so
  every request that carries the field costs one extra call while the server refuses it.
- **Messages streams send token usage together with the stop reason.** Some Chat providers report usage before the
  finish reason. A Messages client got it early, and the closing `message_delta` had none. It now arrives on the
  `message_delta` that carries the stop reason, so a client that shows usage while the reply runs sees it only
  at the end.
- **A refused effort level is remembered when the request leaves thinking out.** When a Claude model answers that
  it does not support the effort level sent, routectl already retried at a level the model takes. For a request
  with no `thinking` it now also remembers the answer for that provider entry and model, so later requests go
  out at the supported level at once instead of being refused first. Any other refusal of such a request is
  still repaired each time and not remembered.
- **A provider that refuses the one-tool-call-at-a-time setting no longer fails every request.** Some Chat providers
  answer `parallel_tool_calls` with an error. routectl now retries once without the field, remembers the refusal for
  that provider entry and model, and leaves the field out from then on, for Messages, Responses and Chat clients. The
  model may then make several calls in one reply, so leaving the field out is logged and counted for each provider
  and model it happens on, also when a Chat client's own `false` is dropped, which was reported as no loss before.
  This covers `openai-chat` providers and the refusal wordings listed in `docs/PROVIDER-QUIRKS.md` under "One tool
  call at a time". A model server on this machine gets the retry, but its refusal is not remembered. Chain order does
  not change. To notice a provider that starts accepting the setting, routectl sends it again on the first
  non-streaming completion after a restart that asks for one tool call at a time and offers tools, and on about one in
  100 after that; streams and token counts never run this test. Once the memory has expired, requests carry the
  setting again, and an accepted request for one tool call at a time ends the memory. If the setting is still refused,
  that request costs one extra upstream call. New counter: `rc_field_preflight_lossy_drops_total`.
- **A Chat client's freeform tool reaches a Chat upstream.** A request to `/v1/chat/completions` that declared
  `{"type": "custom", "custom": {"name": ...}}` used to be refused with a 400 (``missing field `name` ``). An
  `openai-compat` provider now receives the tool as the client wrote it, in its place among the other tools
  (a `cache_control` marker aside).
  - A custom tool with a top-level `name` still reaches `openai-compat` as a function. A `custom` body beside the
    name, a `defer_loading` hint and any member routectl does not know are left out, and a request that loses one
    now always counts as `foreign_dialect_extra`.
- **A freeform tool is no longer sent to a provider whose format has none.** routectl does not translate a freeform
  tool, so it leaves one out, logs it once per target tried without its name or content, and the request goes on
  without it. This covers the Chat form and the OpenAI Responses form (`{"type": "custom", "name": ...}`, Codex's main tool
  in some modes), wherever the client declared it. `anthropic-api` and `bedrock-invoke` used to receive the Responses
  form raw, and `gemini` as a function without its grammar. **If you rely on such a tool, route that client to a
  provider that speaks its own format.**
  - A `tool_choice` naming a left-out tool, in any spelling, is not sent either. `anthropic-api` and
    `bedrock-invoke` send `auto` instead, `gemini` lets the model choose, and the others send none. When no tool is
    left, no choice is sent. `anthropic-api` and `bedrock-invoke` send `auto` for every choice typed `custom`, also
    one that names a function. `openai-compat` still sends no choice in the freeform form.
  - A Responses client's past `custom_tool_call` and its `custom_tool_call_output` are left out together, as before,
    and now counted.
  - A `tool_choice` that demands some tool call (`required`, `any`) is not sent when no tool is left to call, now on
    Bedrock Mantle too and for the Chat form on every `openai-responses` provider. `anthropic-api` and
    `bedrock-invoke` then keep the request's thinking, which a forced choice removes. This also applies when the
    only tools are functions left out because two namespaces hold the same name.
  - `anthropic-api` is no longer sent any `tool_choice` when a Responses client's only tools are an empty namespace
    or hosted ones in an `additional_tools` item.
  - `bedrock-converse` reads the `type` of a `tool_choice` that has one before a Converse key beside it. This matters
    only for a choice that says two things.
  - A freeform tool whose top-level `name` is null, with its name in `custom`, is accepted. It used to be refused with
    a 400 from a Chat or Messages client.
  - A request that forbids tool calls (`none`) loses nothing with its freeform tools, so they are neither counted nor
    logged. Two exceptions: Bedrock Mantle still counts them, and so does `gemini` for `{"type": "none"}`, which
    routectl sends it as `AUTO`.
  - `openai-compat`, `anthropic-api`, `bedrock-invoke`, `bedrock-converse` and `gemini` count all of this once per
    request as the new drop class `freeform_tool_unrepresentable`. It replaces, for freeform tools only,
    `non_custom_tool_unrepresentable` on `openai-compat` and `builtin_tool_unrepresentable` on `bedrock-converse`,
    and for a choice in the freeform form `tool_choice_shape_unrepresentable` on both, unless that choice names a
    function that is sent.
    `openai-responses` keeps `unknown_member_withheld`.
  - A capability restriction on `custom` no longer applies to a target that leaves out the freeform tool, unless it
    is sent another tool typed `custom`. One on `forced_tool_choice` no longer applies to a target that leaves out a
    freeform tool and with it a choice that names the tool, or that demands some call (`required`,
    `{"type": "any"}`) when no tool is left. Both still apply when another target in the chain would send the tool or
    the choice and is not itself restricted: the request then moves on to the next target in the chain, which may
    leave the tool out too.
  - A reply to a request sent without the freeform tool, or any other tool typed `custom`, no longer changes what
    routectl has learned about `custom`. Nor does one to a request whose body forces no call, with or without a
    freeform tool, change what it has learned about `forced_tool_choice`: a success does not clear a refusal, and a
    rejection does not renew one.
- **A Responses client's `{"type": "custom", "name": ...}` `tool_choice` reaches the OpenAI API and ChatGPT as
  written.** It used to be sent as a function choice. Bedrock Mantle, which is not sent freeform tools, is no longer
  sent a choice naming one, nor a choice typed `custom` that names no tool it is sent.
- **A request whose history holds a Chat freeform tool call is refused by every provider kind but
  `openai-compat`.** A past `{"type": "custom", "custom": {"name": ..., "input": ...}}` call used to reach the other
  kinds without its name and input, or not at all, when the request did not declare the tool; a request that did got
  the 400 above. routectl does not translate one to any other format, so such a target now refuses the request
  before sending anything, and a completion or stream goes on to the next target in the alias's chain. A past call
  typed `custom` that holds neither a `custom` body nor a named function is refused the same way. If no target
  serves the request, the client can get a 400 that says a past freeform tool call cannot be sent in this
  provider's format, or the error another target answered with. **If you relied on such a conversation continuing
  on another provider kind, keep it on an `openai-compat` target.** Function calls are unchanged.
- **An image a client gives by file id is sent, or the request is refused.** A Responses client can name an uploaded
  image by `file_id` instead of `image_url`. routectl used to leave such an image out, so the request seemed to work
  and the model answered without seeing it. An `openai-responses` provider now receives the `file_id` and `detail` as
  sent, in messages and in tool outputs. Every other provider kind cannot use the id, so a request that used to get
  an answer there now fails with a 400 that says where the image is and to send it as a URL or a data URI. In a
  fallback chain, a later `openai-responses` entry still gets the request. An image by file id in an assistant
  message is refused by every provider; send it in a user message. A Chat Completions client's `image_url` object
  that holds a `file_id` and no `url` follows the same rules, except that an `openai-chat` provider outside Bedrock
  Mantle still receives it unchanged. Images given by URL or data URI are not affected.
- **The usage database moves to schema 24, and its upgrade is safer.** Schema 24 changes only an index, so that
  one index serves the usage reports split by credential source; no column, row or answer changes.
  - Stop every other routectl that uses the database before the first start. While another process has it
    open, the new one waits up to 60 seconds and then does not upgrade. The other process keeps recording.
  - The first start answers no request until the upgrade has ended. We saw up to about 80 seconds with 3
    million requests on a fast computer; a slow disk takes longer.
  - routectl copies the database first and checks for room: 1.5 times its size, plus 17 MB, beside it. We saw
    the copy and the upgrade use about 1.3 times its size.
  - If the upgrade is refused or fails, routectl keeps serving but records no usage until a later start
    succeeds. One ERROR line names the cause and what to do. Each start tries once.
  - Failed attempts no longer remove older copies. Copies are cleaned up only after an upgrade has finished,
    and a new copy never replaces an existing one.
  - Version 0.10.0 cannot open the upgraded database. To go back, restore the copy made before the upgrade;
    usage recorded since then is lost. See "Restoring the usage database" in `docs/CONFIGURATION.md`.
- **Breaking for Rust users: usage types carry the recorded credential source.** In `routectl_usage`, `GroupKey` gains
  `source`, `QueryMetrics` gains `credential_sources` and `QuotaSnapshot` gains `extras`, so add them to any
  literal. `RowCost` gains `Estimated` and `NoUsage`, `QueryError` gains `UnmatchedLifetimes`, and `OpenError`
  gains `InUse`, `NoRoomForCopy` and `NoRoomForBuild`, so an exhaustive `match` needs new arms.
  `QuerySpec::entry_accounts` and `routectl_router`'s `AccountIdentities::entry_accounts` are removed, because
  seat labels no longer follow the config. For the client grouping, `GroupKey` also gains `client`, `GroupDim` gains
  `Client`, and `GroupDim::ALL` has five entries.
- **Breaking for Rust users: `routectl_core::ChunkDelta` gains `refusal`.** It holds streamed refusal text, as
  `Message::refusal` does for a whole reply. Add it to any literal or pattern that names every field, or use
  `..`. The router counts a chunk with non-empty refusal text as content, so such a stream is the answer and
  does not fall back.
- **Breaking for Rust users: the doctor's capability matrix types gain public fields.** In `routectl_router`,
  `MatrixCell` gains `evidence`, `ceiling` and `ceiling_usable`, and `MatrixNicknameAction` gains `evidence`. A
  crate that takes routectl from Git or by path and builds either type with a struct literal, or matches every
  field without `..`, no longer compiles until it names them. Code that only reads the types is not affected.
  In the JSON of `routectl doctor` and `/status/doctor` the same change only adds keys.
- **"Served by fallback" counts only requests that succeeded.** The figure on the dashboard's Now tab, and
  `fallback_served` in `/status/query`, used to count every request recorded at a later entry of its chain,
  including those that failed, were cancelled or whose client left. They now count a request only when a
  later entry answered it successfully. The share is still of all requests, and reads `-` when there are
  none. The line under it on Now always gives the count, as in "0 of 100 req"; it used to be empty at zero. The
  `/status/query` `schema_version` is now 7.
- **The cache-hit rate counts only the requests that reported a cache read.** `hit%` and the `cache hit` line in
  `routectl usage`, `cache_hit_pct` in `/status/query` and the dashboard's Cache hit figures used to take in
  the prompt of every request that shared a model, provider, upstream, alias, provider kind and seat with one
  that reported a read. Each request now decides for itself: one with no report is left out, and one that
  reported zero adds its prompt. The rate can read higher than before where some replies carry no cache
  figure. The dashboard explains the figure as "Reported hits and misses, weighted by prompt tokens." Part of
  `/status/query` schema 7.
- **Seat groups name the credential recorded with each request, not today's config.** In `routectl usage --by
  seat`, `/status/query` grouped by `seat` and the dashboard's Accounts tab, a request with no recorded login
  used to be labelled from the current provider entry, so switching, renaming or removing a provider moved its
  past requests. A request served with a configured API key or cloud credential now stays under `#<provider>`,
  one that used the client's own credential is under the new `(client-provided)`, and the rest are under
  `(unattributed)`. Three kinds of request leave their key account's row for `(unattributed)`: those an older
  version recorded without saying which credential served them, those refused before any attempt, and those
  dropped in flight, which record no attempt. Part of `/status/query` schema 7.
- **Capability displays say how strong each learned fact is and what it does.** The Models pane and the
  `routectl doctor` grid read a learned capability by its evidence: `Suspected (1 observation)` and
  `Possibly ignored` (each with a visible note that routing is unaffected), `Refused` and `Verified`; a beta
  flag the shipped Bedrock seed withholds reads `Withheld by default`. A learned output limit reads in grouped
  digits (`8,192 tokens`), or `Unusable limit` for a stored value below the floor, never as a refusal, with a
  fallback note only when the cell reports `route_away`. When the seed still withholds a flag under a learned
  suspicion, or under any learned row while learning is off, both surfaces name the default apart: Models
  reads `Withheld by default` with a note naming the learned fact (`Learned suspicion does not affect
  routing`, or `Learned suspicion not in use` / `Learned refusal not in use` with learning off), and
  `routectl doctor` reads
  `suspected (1 observation)[live] routing unaffected; withheld by default[seed]->withhold` (or
  `refused[live] not in use; ...` with learning off). In `routectl doctor`, a cell whose nicknames disagree
  words each nickname the same way; Models shows such a cell as `Differs by nickname`. Capability names are
  plain labels (`Output limit`, `Web search`); the grid keeps the technical key in a second header row and
  Models keeps it in the tooltip. With learning off, other learned rows in Models read `Stored, not in use`,
  and Doctor's `learning` warning now says stored entries are neither used nor updated while eligible requests
  can still be repaired after a rejection. Machine-readable output only gains fields: `evidence`, `ceiling`
  and `ceiling_usable` on doctor matrix cells (and `evidence` on each `nickname_actions` entry), the same on
  Models capability cells with `label`, `ceiling` and `ceiling_usable` on `/status/health` learned rows, and
  `learning_enabled` on `/status/models`. These fields change no existing token and raise no schema
  version; the new action `adjust`, in its own entry above, does both.
- **The dashboard's error rate leaves out cancelled and disconnected requests.** Traffic's Error rate is now
  errors divided by successes plus errors, where it used to divide by every request, so cancellations and
  client disconnects no longer lower it. A group with neither a success nor an error reads `-` instead of
  `0%` and sorts last. An opened row lists the two counts, and Requests still counts
  every request. On the Now tab, the line under Requests says "no errors" only when something succeeded, and is
  left out when nothing succeeded or failed.
- **The dashboard's Now tab tells an unreported cache read from a zero.** When no request in the range reported
  a cache read, Cache traffic's Read figure is `-` instead of `0`, its line has a gap instead of a zero, and
  the lines under Cache traffic and Cache hit say "no cache read reported". They used to read "0.0x read
  amplification" after a cache write, and "no cache hits yet". A reported zero still reads `0`.
- **The dashboard's cost counts every priced request once, and shows which credential served it.** The one estimated
  figure on Now, Accounts and Traffic is now the sum of `credential_sources` in `/status/query`. It is labeled
  "Estimated cost" on all three, and the `*` mark with its note "at API prices" is gone, because every figure is an
  estimate at API prices. The label says so on hover and on keyboard focus, and so do other labels and column heads
  that have an explanation. On Now and Accounts a dollar figure that leaves out usage without a price says "some
  prices missing", and a cost with no price at all says "no price". The hint of Now's cost label also names what is
  left out. Traffic shows the column next to Requests. An opened Traffic row lists the dollars under "Cost by
  credential", with `-` for a credential whose requests have no price; a row served by configured credentials alone
  has no list.
- **The dashboard no longer misreads an idle login, poll or link.** An account with no reading yet says "no reading
  since restart", because older readings are not loaded back at start. A login or API key whose models could not be
  loaded says "failed to load" instead of "not built", and Accounts says that routectl's log has the reason. With
  `[usage] poll = false` the usage poll job reads "Off", not "Running", with no sweep counts under it, and
  `/status/accounts` gains `poll_switched_off`. A link that opens Now for one provider or model no longer shows its
  figures as those of all providers: "All providers" then reads "not read while scoped". A trend line of zeroes runs
  along the bottom, and the page has a main heading for screen readers.
- **`cost_usd` in `/status/query` is now the estimate for requests served with a configured credential.** On every
  group, the totals and every series bucket it equals
  `credential_sources.configured_credential.estimated_cost_usd`. It is an estimate at API prices, not real
  spending, and does not say who paid. It used to follow the provider's current config, so switching, renaming
  or removing a provider moved past usage in or out of it, and usage of a client's own credential counted in
  it. Usage of managed logins, of a client's own credential and of an unknown source is now never in it. Usage
  that older versions recorded without a credential source, past subscription use included, reads as `unknown`:
  it leaves this field and stays in the sum of `credential_sources` and in the dashboard's figure. A
  subscription token pasted into the config is recorded like an API key, so it counts as a configured
  credential. `cost_status` describes `cost_usd` alone: a set of client-provided requests can read `unpriced`
  and still have an estimate in `credential_sources`. `equivalent_cost_usd` also follows the recorded
  credential now, and still covers managed logins only. A request with no attempt and no usage no longer adds a
  `$0` or makes a set `partial`. A script that wants the whole estimate should add up `credential_sources`. A
  past estimate can still change when a provider name is pointed at another endpoint of the same kind; see
  [Model prices](docs/CONFIGURATION.md#model-prices-modelsxpricing). Part of `/status/query` schema 7.
- **Concurrent status reads no longer reverse the needs-attention list.** When two `/status` or
  `/status/attention` reads observe the daemon in one order and finish in the other, the older observation no
  longer rewrites the remembered history: an item is not marked recovered before it was first seen, and its
  `since_ms` does not restart. Each source is ordered on its own. Router and daemon items follow when each read
  sampled them; a read with an older sample leaves their history unchanged and lists only the items it and the
  remembered state both hold active, plus recorded recoveries. `doctor_failure` items follow when each read's
  doctor gather ran; a gather that overlapped a newer applied one leaves doctor history unchanged, and that
  read lists its own doctor findings with a null `since_ms` and `recovered_at_ms`. Sequential reads are
  unchanged.
- **A cache read an upstream reports as zero is now recorded and returned as zero.** Gemini replies, complete
  and streamed, and Anthropic and Bedrock Invoke streams could drop a stated zero, so it read as "not
  reported". The usage ledger now stores the zero, and clients can now receive it where the field was missing
  before: `cache_read_input_tokens: 0` in Anthropic Messages and Chat Completions usage,
  `input_tokens_details.cached_tokens: 0` in Responses usage. A count the upstream does not report stays
  absent, a positive count on a stream's first event still wins over placeholder zeros at its close, and
  prompt totals are unchanged. Rows already in the ledger are not changed. The `cache_auto_outcome` warning
  now fires only on a stated zero: a reply that wrote to the cache and reported no cache read no longer logs
  that line.
- **An attempt deadline is now the `timeout` failure class.** A completion or token count that outlives
  `request_timeout_ms`, or a stream with no content within `stream_first_byte_timeout_ms`, logs and records
  `timeout` instead of `network-error`. A completion's same-target retries after a deadline follow
  `[retry.classes] timeout`; with no `timeout` count they keep the `network-error` cap, so a config that sets
  only `network-error` behaves as before. A token count or stream whose deadline expires still walks on to the
  next eligible target without a same-target retry. Transport failures stay `network-error`; the client
  response, fallback and breaker accounting are unchanged. The `retry class policy` rows of
  `config show --effective` and the `/status/config` panel read `source=config` for `timeout` when it inherits
  a `network-error` count.
- **The `routectl usage` quota line says how old its reading is and when that window resets.** The line now ends
  in `read=<age> ago`, because it shows the last recorded reading for an account name and is not a live
  check. For Anthropic accounts `reset=` is now the reset of the 5-hour window that `utilization=` measures; it
  used to be the general reset, which can belong to another window. It reads `-` when the matching reset was
  not recorded. `overage=` is renamed `overage_status=`: it is the status the provider sent, not proof of
  billing. A script that reads `overage=` needs the new name.
- **The cost column of `routectl usage --detail` splits its estimate by credential source.** `$` is the estimate
  at API prices for requests sent with a configured credential; charges are not recorded. Managed logins
  (`sub`), the client's own credentials (`client`) and requests that do not record a source (`unknown`) follow
  with their own `~$` amounts, as in `$5.00 (+sub ~$12.34, +client ~$4.00, +unknown ~$8.00)`. The source is the
  one recorded with each request, so changing a provider's credential no longer moves past amounts between
  them. Requests recorded by older versions can read `unknown`. `partial` now appears once, after the amounts,
  and only when some usage has no price: a row that mixes sources and is fully priced no longer has it.
- **`routectl usage --detail` no longer prints advisory trim lines.** The `would-trim`,
  `near-lossless-attribution` and `shadow` lines are gone: they estimated a trim that was never applied to a
  request. Every other line is unchanged, apart from the section below.
- **`routectl usage --detail` no longer lists `k-suppressed sessions`.** The setting behind the section is retired, see
  `k_gated_emission` below. The stored rows are kept and still count in the cache-breakpoint line. **Breaking for
  Rust users:** `routectl_usage` no longer exports `suppressed_sessions`, `SuppressedSessions`,
  `SuppressedSessionRow` or `SUPPRESSED_SESSION_CAP`.
- **`routectl usage --k-calibration` is removed.** The flag and its report, which scored past cache-reuse
  predictions, are gone; passing it is now an unknown-argument error. All other `routectl usage` output is
  unchanged. Token-count calibration is a separate feature and is not affected.
- **`routectl prompt-size` no longer prices a hypothetical cut.** `--hypothetical-d`, `--steady-state`,
  `--hypothetical-k` and `--c-after` are gone with the cache-break economics section they printed; passing any
  of them is now an unknown-argument error, so drop them from scripts. The size breakdown, auto-emit and
  reduction sections are unchanged.
- **Breaking: `[cache] k_gated_emission` is retired.** A config that still carries it, set to `true` or `false`,
  is refused at startup, on reload and by the config commands until you delete the line by hand; routectl does
  not edit the file. Check your config before you update, because the daemon does not start with the key
  present. If it was `true`, automatic cache markers it skipped on sessions with little measured reuse are now
  sent. Every other config sends the same requests as before. Usage rows that recorded
  `auto_skipped:k_below_break_even` are kept and still count in the cache-breakpoint line of `routectl usage
  --detail`, and no new ones are written. The
  reload log line no longer carries `k_gated_emission_before` and `k_gated_emission_after`. For Rust users,
  `routectl_router::CacheConfig::k_gated_emission` is removed.
- **Breaking for Rust users: the prompt-cache break-even arithmetic is removed.** `routectl_router` no longer
  exports `GateDecision`, `KeepReason`, `PrefixReductionCandidate`, `break_even_k`, `evaluate`, `cache_rules` or
  `CacheRules`. No config key, request or report changes.
- **routectl no longer keeps a per-session cache-reuse record.** Nothing used it any more. It is not rebuilt from
  the usage database at startup, and the log lines `warmed K-estimator session store from usage ledger`,
  `usage ledger read failed during K-estimator startup warm; leaving store cold` and `K-estimator warm rebuild
  hit the row cap; warm state may be truncated` are gone. Token-estimate calibration is unchanged.
- **Breaking for Rust users: the per-session cache-reuse estimator is removed.** `routectl_router` no longer exports
  `Confidence`, `EstimateSource`, `K_SESSION_CAPACITY`, `KEstimate`, `KEstimator`, `KQuery`, `KSessionKey`,
  `KSessionStore`, `KSessionWindow`, `LedgerBackedK`, `LedgerReader`, `LedgerSampleRow`, `Sample` or
  `rebuild_into`. The `Router::k_session_store` field, `Router::carry_over_k_store_from`,
  `Router::record_k_sample` and `LiveSampleSink::record_k_sample` are gone too. Nothing replaces them.
- **routectl no longer records hypothetical trims.** It stopped estimating what trimming a long conversation
  would save, scanning it for repeated or superseded tool results, and comparing trimmed prefixes between turns.
  Requests sent upstream are unchanged. The `would_trim_*` columns stay in the usage database and are empty on
  new rows. The debug log lines `would_trim_shadow_misfire: trimmed cacheable prefix shifted turn-to-turn` and
  `near_lossless_candidate priced (log-only, not persisted)` are gone. A config that still has the retired
  `trim` table is refused as before, and the message now says nothing replaces it. For Rust users this is a
  source break: the ten `would_trim_*` fields of `routectl_router::DispatchMeta` and
  `routectl_usage::UsageRecord` are removed, so drop them from any `UsageRecord` literal. `routectl_router` no
  longer exports `ElisionMark`, `NearLosslessMarks`, `SteadyStateTrimParams`, `SteadyStateTrimPlan`,
  `ShadowOutcome`, `ShadowStore`, `collect_near_lossless_marks`, `near_lossless_candidate`,
  `propose_steady_state_trim` or `trimmed_prefix_fingerprint`; nothing replaces them. `routectl_usage` no longer
  exports `would_trim_summary`, `shadow_misfire_summary`, `near_lossless_attribution_summary`,
  `k_calibration_summary` or `read_reuse_samples_since`, or their result types `WouldTrimSummary`,
  `ShadowMisfireSummary`, `NearLosslessAttributionSummary`, `KCalibration` and `ReuseSampleRow`.
- **Old trim estimates are cleared from the usage database.** The first start of this release begins emptying the
  eleven `would_trim_*` columns, once per database, in small background steps between usage writes. You do not
  have to do anything. No other value changes and no request row is removed. Each step briefly needs some free
  disk space. You can stop routectl normally at any time, and the next start continues; with constant traffic the
  clear waits for a pause. While it runs, a forced kill is somewhat more likely to lose usage that was not
  written yet. This is not a secure erase: old bytes can stay in the file, and existing backups keep the values.
  If you go back to v0.10.0 after the clear has finished, estimates it adds stay after you upgrade again. See
  [Removed trim measurements](docs/CONFIGURATION.md#removed-trim-measurements).
- **Breaking: the "markers sent, no cache activity" check is gone, and `cache_hit_observable` has no effect (doctor
  schema 35).** The check could be false, and it advised a change to `cache_capability`. It is gone from three places:
  - `routectl doctor`, `/status/doctor` and the dashboard's Doctor tab no longer have the `Cache markers` section,
    and `panels.cache_markers` is absent, not `null`. A script that reads the report must accept `schema_version` 35
    and stop expecting that panel.
  - `routectl usage --detail` no longer ends with the `cache-ignore:` block.
  - The log no longer has the lines of the 15-minute check, whose `event` is `cache_markers_without_cache_activity`,
    `cache_markers_without_cache_activity_cleared` or starts with `cache_ignore_`. Remove any alert on them.

  The `cache_hit_observable` key of `cache_capability` is still accepted and still required in that table, but nothing
  reads it now, so no config has to change. Breaking for Rust users: `routectl_usage` no longer exports
  `cache_ignore_lanes`, `CacheIgnoreLane`, `CacheIgnoreLanes`, `CacheIgnoreRule` and `CACHE_IGNORE_LANE_CAP`, and
  `routectl_router` no longer exports `CacheMarkersPanel`. The field `DoctorPanels::cache_markers` is removed, so drop
  it from any `DoctorPanels` literal.
- **`routectl doctor` no longer reports a hypothetical trim (doctor schema 33).** The would-trim block is gone
  from the text output, and `panels.would_trim` is gone from `routectl doctor --json` and `/status/doctor`: it
  estimated a trim that was never applied to a request. The key is absent, not `null`, so a script that reads
  `panels.would_trim` must stop expecting it. One that checks `schema_version` must accept 35, the version this
  release ships. For Rust users this is a source break:
  `routectl_router::WouldTrimPanel` and the field `DoctorPanels::would_trim` are removed, so drop the field from
  any `DoctorPanels` literal.
- **A `store` override on an API-key Responses provider no longer takes effect.** Every request to an
  `openai-responses` provider is now sent with `store: false`, and a `store` setting from any source is ignored.
  One from `payload_extras`, a Chat Completions client or an Anthropic Messages client is noted in a `debug` log
  line on each such request. Before, `store = true` in the `payload_extras` of a provider or model using an API
  key was sent as written. A config with the key still loads there, so you can delete it. If you fetch responses
  from the provider by id, that stops working for requests sent through routectl. Those requests now also ask for
  `reasoning.encrypted_content`, unless an `include` array is set; that array is sent as before. ChatGPT logins
  and Bedrock Mantle already worked this way. `store` is a request parameter, not a promise about what a provider
  keeps. See [payload_extras merge](docs/CONFIGURATION.md#payload_extras-merge).
- **Past usage is no longer priced through a provider of another kind that took over its provider's name.**
  Cost estimates in `routectl usage`, `/status/query` and the dashboard read the price table through the current
  provider entry only while its kind matches the kind recorded with the request. Otherwise the request is
  priced as if its provider had been removed: Anthropic, OpenAI Responses, Gemini and Bedrock usage keeps its
  vendor's table price, and OpenAI-compatible usage has none. A request with no recorded kind is priced as
  before. Pointing a name at another endpoint of the same kind, or changing its `cloud`, can still change past
  estimates, because the usage database records neither. See
  [Model prices](docs/CONFIGURATION.md#model-prices-modelsxpricing).
- **Breaking: a config whose aliases nest more than 8 deep is refused.** Startup, `routectl config check` and a
  config reload now refuse it with an error that names the alias the path starts from, the limit and the path.
  Such a config used to load, and then every request that reached the deep path failed with a `config_error`.
  Only steps from one alias to another count, not models or the number of fallbacks. After you update, run the new
  version's `routectl config check` before you restart the daemon, because it does not start with such a config,
  even if no request uses that alias. Earlier versions do not report it. A refused reload keeps the previous
  config serving. To fix it, point one alias on the named path at a later one.
  See [Model routing](docs/CONFIGURATION.md#model-routing-aliases).
- **Breaking: a config that names an unknown login provider is refused.** An `oauth://` reference in a provider's
  `credential` or `account_id_ref`, or in `[server.auth].tokens`, must name `anthropic`, `codex`, `xai` or
  `antigravity`. The refusal names the provider entry and the setting, or the token's position counted from 1, and lists
  the known providers. It applies at startup and to every command that validates the config; a refused reload keeps the
  previous config serving. After you update, run the new version's `routectl config check` before you restart the daemon,
  because it does not start with such a config. `routectl doctor` also names the setting to correct;
  `routectl provider probe` does so for `credential` only. See [`credential`](docs/CONFIGURATION.md#credential).
- **Breaking: two reasons for a refused config reload are gone from the status answer.** The `reload` finding of
  `/status/doctor` no longer has the reasons `boundary_not_admitted` and `boundary_not_durable`. routectl had already
  stopped sending them, because a config reload no longer does the step they were about. A script that looks for
  either name can drop it. The reasons `config_load_failed`, `loader_panicked` and `router_build_failed` are
  unchanged.

### Fixed

- **A Responses client's list of texts as a tool result reaches a Responses provider as a list.** Codex sends the result
  of an MCP tool this way, and routectl joined the texts with newlines into one string. The model still got the text, but
  not the list the client wrote. A list of texts now stays a list, also with one text or none. Results from
  Messages and Chat clients, and results sent to providers of another format, go out as before. A conversation that
  was already running may miss the provider's prompt cache once after the upgrade.
- **A long freeform tool call reaches a Responses client.** When a streamed reply from an `openai-responses` provider
  opened with a call to a freeform tool, such as Codex's script and patch tools, and its input came in more than about
  60 pieces, the request failed with `emitted more than 64 carriage-only chunks before any content`. Retries failed the
  same way, until the model was paused. The call now arrives whole, whatever its length. The same is fixed for a long
  function call on a Codex login to a tool with optional arguments, which routectl holds back until it is complete.
- **Models on Bedrock Converse that do not sign their thinking answer past the first turn.** When a Messages client such
  as Claude Code sent such a model's thinking back, routectl passed on an empty `signature`, and gpt-oss-120b refused
  the request. The empty signature is now left out and the thinking text is still sent. A real signature is sent
  unchanged.
- **A busy usage database no longer looks like a failure on the dashboard.** routectl reads the database for one dashboard
  query at a time, so a second open page was enough to replace the figures with a red "Not answering; retrying". The page
  now asks again on its own. The last figures stay, and when the wait is longer they are dimmed and say since when they
  are old. After 15 seconds an amber message above them says that the database is still busy, and Refresh asks again at
  once; it stays dimmed until that read has ended.
- **Refresh on the dashboard keeps the keyboard focus.** Pressed by keyboard it lost the focus, and the next Tab started
  from the top of the page. Its focus ring stays clear while the button is dimmed.
- **Old usage figures on the dashboard say so where they stand.** When the figures could not be refreshed, Now only
  dimmed them, and Traffic put a line above its buttons that pushed them down. The words are now in the head of the
  section, where they push nothing down, and in the tooltip of the greyed cells on Accounts. A provider chosen on Now no
  longer reads "No data for this scope" before its figures were read.
- **A "Needs attention" item that recovers shows it at once, also while its fix command is selected.** The old card used to
  stay, beside "Nothing needs attention now.", until the selection ended.
- **Temporary files of an interrupted login save are removed.** routectl removes them at the next login, logout or
  renewal. While `credentials.json` cannot be read, they stay. Files left by earlier versions stay.
- **The wire check names the right tool when one was left out.** When routectl left a tool out of a Messages request and
  removed a cache marker setting from a later tool, the check reported that removal as an unexplained loss and could
  miss a real one on another tool. When a provider then refused a cache marker routectl had added to a later tool, the
  request failed. It is now sent again without the marker, except when routectl had moved that tool while sorting the
  tools of a request on a Claude login.
- **A Responses request whose `input` is plain text no longer causes a false warning.** The log said `wire check found an
  unexplained difference` at `/input`, although the text was sent in full. A text that is lost or changed on the way is
  still reported, and so is an empty one, which is sent as an empty list.
- **Each part of a streamed reply reaches the client at once.** A client that is slow to acknowledge what it has
  received, such as a plain Python HTTP client, got some parts of a streamed reply about 40 ms late. In a test with a
  part every 3 ms that was about one part in four. Claude Code and Node were not affected. routectl now sends each part
  without waiting (`TCP_NODELAY`), on its own port and, when `[mitm]` is on, on the proxy's port and through its tunnels.
- **A Codex login sends its own region.** Every request, usage reading and token renewal of an `oauth://codex` login
  said `us` in the `x-openai-internal-codex-residency` header, whatever the login's region. The header now carries the
  region the login's access token names, and is left out when it names none. A new sign-in sends none, and a
  `header_extras` entry still replaces it on requests. See `codex_version` in `docs/CONFIGURATION.md`. For Rust users:
  `RESIDENCY_HEADER_VALUE` is gone, `login_residency` reads the region, and `codex_default_headers`,
  `default_identity_headers` and `CodexIdentity::identity_headers` no longer hold it.
- **A thinking budget routectl wrote stays below a lowered output limit.** When a model refuses adaptive thinking,
  routectl asks again with a budget sized to the output limit. When that limit is lowered afterwards, the budget now
  follows it. A limit of 1024 or less leaves no room for a budget and is not applied beside one: the provider's error
  stands. A budget the client sent is never changed by a lowered limit.
- **A fallback between two Bedrock Mantle accounts no longer fails on the first account's reasoning.** Mantle refuses
  encrypted reasoning that another account made. routectl now asks the same target once more without any earlier
  reasoning, the account's own included, for every client, and remembers nothing. A conversation that holds only an
  account's own reasoning keeps it. As long as it holds the other account's too, each turn on this account costs one
  extra refused call. A Responses client was refused once before; after that its reasoning was left out there without
  notice. See "Reasoning replay is per-LANE" in `docs/PROVIDER-QUIRKS.md`.
- **On Windows, a learned restriction keeps its deadline when the machine restarts.** Before, everything learned before
  the machine's last start was read as learned just now and got a full new `decay_hours`. Linux and macOS were not
  affected.
- **`inference_geo` set to `global` no longer fails every request on a Claude subscription login.** The login refuses the
  field whatever its value. routectl now asks once more without it, remembers the refusal, and leaves `global` out of
  later requests there. A refusal never makes routectl remove another value, such as `us`, whether a client or
  `payload_extras` set it. A target of a format without this field still gets the request, without the field. See
  "`inference_geo` refused for a subscription login" in `docs/PROVIDER-QUIRKS.md`.
- **Citations are no longer sent to Chat Completions targets when the client uses another format.** When a conversation
  with cited answers, from Claude or from Bedrock Converse, goes on to such a target, the text is sent as before but
  without its `citations`, a member the Chat format does not have. This also changes requests that work today: no
  provider was asked whether it refuses the member. The loss is counted as `citation_unrepresentable`. A Chat client's
  own request is not changed.
- **Cited text in Bedrock Converse replies reaches every client.** In a reply that was not streamed, answer text that
  rests on a source was missing from the answer a client reads. It is now ordinary answer text, in its place. Messages
  clients also get the citations of documents and search results, whole and streamed, but not those of web pages. They
  now get the text blocks of a Converse reply apart, as Converse sent them. See "Citations in a reply" in
  `docs/PROVIDER-QUIRKS.md`.
- **A Responses client is shown a Chat provider's reasoning once when redacted Claude reasoning comes late.** When a
  provider streams its reasoning both as plain text and as a signed Claude entry, and a redacted Claude entry follows,
  the text could appear a second time after the signed item had gone out, or not at all when it had not.
- **Streamed reasoning on the `deepseek` and `vllm` dialects is one thinking block.** A Messages client got a thinking
  block for every piece the provider streamed. It now gets one block per unbroken run of reasoning, and text the
  provider also sends in `reasoning_details` is shown once, as on the default dialect. Chat clients get the same reply
  as before.
- **Every Claude Code request on a Claude login begins with an identity line.** Claude accepts the line only as a block
  of its own at the start of `system`. Unless the first `system` block, or the whole `system` string, is exactly one of
  the three lines Claude Code uses, routectl adds "You are Claude Code, Anthropic's official CLI for Claude." as the
  first block, without a cache marker. One character more or less, a space or a line break included, and the block does
  not count; neither does a line in a later block. Claude Code's billing block is removed first and does not matter
  here. The client's own content follows as sent, and token counts include the line. A request that begins with a line
  gets no other, and `cloak_mode = "never"` adds nothing. The third line, "You are Claude Code, Anthropic's official CLI
  for Claude, running within the Claude Agent SDK.", is now recognized. For clients without the Claude Code session
  header, and under `cloak_mode = "always"`, a block that is exactly that line is therefore left out of the system text
  moved into the first user message, like the other two.
- **A login that is not stored is shown as such from the start.** A model outside a pool on a login that is not stored, or
  whose `credentials.json` cannot be read, had its login shown as "logged in" and the page and `routectl doctor` said
  "All routes healthy" until the first background check, and for xAI and Antigravity for good. The login is now listed as
  soon as routectl has started or reloaded, for every provider, until a sign-in or a repaired file ends it, and the
  usage poll leaves out one that is not stored from the start too. A login that is stored but expired is not listed. A request for such a model gets the answer it so far got after the first check:
  still status 503, now "no eligible target for this request (reason: credential_unusable)" and the type
  `credential_unusable`, in place of "server-side credential resolution failed". In a chain the next target answers, and
  when every target fails, the client gets another target's own error instead of that of the missing login, which
  "Needs attention" and `routectl doctor` still name. When that error is the refusal of a target with
  `credential = "forwarded"` because the client sent no credential, its log line names the login in `unusable_login`.
  For Rust users, `Router::log_placeholder_seats` is now `log_unusable_seats`.
- **The advice for a credentials file that cannot be read is the same everywhere and says what removing it costs.** While
  `credentials.json` cannot be read, `routectl login` refuses, yet the config findings of `routectl doctor`, its provider
  activation, "Needs attention" and Accounts advised it. They now say how to make the file readable and that removing it
  drops every stored login. There are three cases: a damaged file, a file of another routectl version, and one routectl
  may not open or that other users can read. A change of the permissions alone is not noticed: send `SIGHUP` after it,
  or restart routectl if it has not read the file since it started. The advice follows the file as routectl last found
  it, also when it is damaged or closed while routectl runs; the logins routectl has read then keep working. A repaired
  or replaced file is read without a restart, also for a model that failed to load. `routectl doctor` shows where the
  file is, in the terminal only. For Rust users, `StoredLogin::Unreadable` holds an `UnreadableLogins`, and `OAuthError`
  has the variant `NotPermitted`.
- **A login with a short-lived token is no longer renewed for every request.** A stored login's token was renewed
  whenever less than five minutes were left, so one issued for less than that, or without a stated lifetime, cost a
  token call for each request. A token is now renewed when less than five minutes or less than half of its life is left,
  whichever is shorter, and one whose lifetime is unknown is taken to live an hour from its issue. Tokens that live ten
  minutes or more are renewed as before. `routectl login`, `routectl refresh` and `routectl whoami` say when a token's
  lifetime is unknown. Breaking for Rust users: `TokenRecord::near_expiry` is replaced by `TokenRecord::is_due`,
  `is_expired`, `expiry` and `has_known_life`, and its field `expires_at_unix` is no longer public.
- **A login set aside as expired is used again once its token has been renewed.** The background check, which covers
  Anthropic and Codex logins, sets a login aside when its token has expired and cannot be renewed. It now takes the
  login back at its next run after the token was renewed, whatever renewed it, a request for example. Until now the
  login stayed out until that new token was itself due for renewal. A pool login that could not be read at the start
  comes back with the reload that follows the renewal, as described under "A pool login comes back by itself" below.
- **A rejected login costs one renewal per login and request, then the next login or the error.** When a provider
  rejects a stored login's token, routectl first retries with the current token if the rejected one was replaced
  meanwhile, then with a newer login from the credentials file, and only then renews. Requests rejected together share
  one renewal, or its final refusal, and a late rejection of an old token no longer renews the new login again or sets
  it aside. A token renewed because of a rejection that is rejected as well, before it has served any request, is not
  renewed again for a minute. Breaking for Rust users: `on_auth_failure` of `Provider`, `TokenSource` and `SecretStore`
  returns an `AuthRecovery`.
- **A login that cannot be renewed right now no longer ends the request.** When a provider rejected a stored login's
  token and the renewal then failed for a passing reason (no connection, a timeout, an error status, an answer without a
  token), the client got the login error at once. The pool's next login now answers, then the next model: whole, streamed and on token counts, which now also move on when the token had to be renewed
  before sending. The login stays in service and later requests try it again. A login that is missing or cannot be read
  is passed over as well; see "A login that is not stored is shown as such from the start". When every target fails, the client gets the error that says the most about the request, for
  example the next model's 429, and the log names the login's failure. A request waits for a renewal as long as an
  attempt may take, then moves on while the renewal is finished; with several rejected logins it waits for each in turn,
  so it can take longer to fail than before. A final refusal is handled as before. For Rust users, the error of
  `on_auth_failure` now decides what follows: `Error::StoredLogin` moves on, and any error but it and a final refusal
  ends the request.
- **A login keeps working until its token expires when the early renewal fails.** routectl renews a stored login's token
  before it expires. When that failed without the provider refusing the login (no connection, a timeout, an error status,
  or an answer without a token), requests on the login failed although the stored token still worked. They now go out with it while it has at least 10 seconds left, and a routectl that starts
  or reloads in such a moment keeps the login in service. Every such failure now starts the pause of 5 to 60 seconds
  before the next try; some started none, so each request asked the provider again. A final refusal and an expired
  token are handled as before.
- **A renewed login that cannot be saved is no longer lost.** When `credentials.json` could not be written after a
  renewal (a full disk, missing write permission, a damaged file), routectl dropped the new token. Where a refresh
  token works only once, the login then needed a new sign-in. The running routectl now uses the renewed login from
  memory and saves it by itself once the file can be written: at the background check each minute for Anthropic and
  Codex, and when a request uses the login, for every provider. A sign-in, a logout or another routectl's renewal
  meanwhile wins. "Needs attention" lists the login until it is saved, and the log says when it is. A stop tries once
  more to save it; if that fails too, it is lost.
  A pool login that was out since the start also comes back as soon as it is renewed, although it is not saved.
- **Saving one login no longer has another one that fails tried again.** After a failed renewal routectl waits 5 to 60
  seconds before it asks the provider again. Each time it saved the renewed token of any login, that wait ended for all
  of them. Its own save now leaves the wait as it is. A change of `credentials.json` by anybody else, such as a new
  login, the first good read of a repaired file, and `SIGHUP` still end it for every login.
- **`routectl test` no longer hides a lost login.** When it renews a login that then cannot be saved, it fails with a
  non-zero exit code, also while the stored token has minutes left and also when another model answered; that answer is
  still printed. It used to succeed, although the stored refresh token can be spent by then. While another routectl
  process keeps `credentials.json` locked it now waits until the renewed login is saved, as `routectl refresh` does,
  and says so after 5 seconds.
- **A locked credentials file no longer holds up other logins.** While another routectl process kept `credentials.json`
  locked, requests on every login waited with the one being written, the background check stopped at it, and a start or
  reload waited without end. Requests on other logins now go on at once, one whose own token still works does too, and
  the check, a start and a reload wait 5 seconds at most for each such login. It comes back once it is saved.
- **A login is no longer lost when the client leaves while its token is renewed.** When a client disconnected, or the
  request ran into `request_timeout_ms` or `stream_first_byte_timeout_ms`, routectl dropped the renewal with the
  request. A new token the provider had already issued was never stored, and where a refresh token works only once, the
  login needed a new sign-in. A renewal that has begun is now finished and stored whatever happens to the request, and
  other requests on that login wait for it instead of starting their own. One that fails after its client left also
  starts the usual pause.
- **Stopping routectl waits for a login that is being renewed.** When the client that needed the renewal was gone, a
  stop, also by Ctrl+C, ended routectl before the new token was saved, and where a refresh token works only once, the
  login needed a new sign-in. A stop now waits for the new token within the 20 seconds it gives the requests in
  progress. When a login is just being renewed, that wait can take up to 20 seconds, also when nobody uses routectl,
  because the background check renews logins too. The other steps of a stop follow after it. A new token can still be
  lost when its renewal takes longer than that, or when routectl is ended from outside before. The log
  names the logins whose renewal is running when the 20 seconds end. Once a stop has begun, only a request that is still
  open starts a renewal, and after the 20 seconds none does. For Rust users, `RefreshOutcome` has a new variant,
  `HeldBack`.
- **A locked credentials file no longer holds routectl up without end.** `routectl login` and `routectl logout` waited
  for as long as another routectl process kept `credentials.json` locked. They now give up after 5 seconds and say so,
  and a sign-in that could not be stored says that the login was not saved. A renewed token is not given up: it is
  saved as soon as the file is free, requests on other logins go on meanwhile, and the log names the wait. Stopping
  routectl waits for such a renewal within the 20 seconds of a stop, and after them for the file for 5 seconds at most.
- **The systemd unit in the guide gives a stop 60 seconds.** A stop can take up to 20 seconds for the requests in
  progress and a login that is being renewed, 2 for a reload that is still running, 12 for saving what routectl has
  learned about models, 5 for the usage records, 5 for a locked credentials file and 1 for a last try to save a
  renewed login, 45 together.
  A unit with `TimeoutStopSec=30` can be killed before the usage records are written, which was already so. To change
  yours, set 60 and run `systemctl --user daemon-reload`. See `docs/RUN-IN-BACKGROUND.md`.
- **A streamed reply that was refused, blocked or cut before any content reaches the client with that ending.** The
  model refused, a filter or guardrail blocked the reply, or the output token limit was reached: the client now gets
  the ending a whole reply gives. It got an HTTP 502 before, or the answer of the next target where the alias had one:
  such a reply no longer moves to another model. The provider's circuit breaker counts no failure for it, and the usage
  row holds its finish reason and tokens. A stream without content that ends in the ordinary way, with a full context
  window or with no reason still moves to the next target. The log names the finish reason of a stream without content.
  See [A stream that ends without content](docs/CONFIGURATION.md#a-stream-that-ends-without-content).
- **A cut, filtered or refused reply reaches a Responses client as unfinished.** From every provider format, with one
  exception, the reply has the status `incomplete` with its reason, and a stream ends with `response.incomplete`. The
  exception is a Gemini reply that holds a tool call: it still reads as completed, however it ended. The reason is
  `max_output_tokens` for a reply cut at the token limit or the context window, `content_filter` for a filtered one, and
  `refusal` for one Claude refused. Streams used to end with `response.completed`, and a refusal, an exceeded context
  window or a Bedrock filter read as completed. `refusal` is routectl's own reason, not one of OpenAI's: by its source
  code, Codex sends a turn that ends with `content_filter` again, and a refused one would be refused again. This was
  read in the source, not run. Chat and Messages clients see no change.
- **A Responses client of a Responses provider gets the reply's sources and message items back.** `annotations` arrived
  as an empty list, whole and in a stream's closing events, and several message items of a whole reply were joined into
  one. Each item now keeps its id, its parts and their `annotations`, whole and streamed. Text parts of one item are no
  longer joined, and live annotation events name the part the client has. Empty text parts are left out of an answer
  that is text alone. The next request sends the items and parts back as separate turns or text blocks. Messages and
  Chat clients see no change.
- **A refused member of a Responses client's past replies no longer fails every later turn.** When a provider refuses a
  member of a message or of its text, such as `annotations`, routectl leaves it out, asks again once, and remembers the
  refusal. The item keeps its place, role and text. A refused value inside a member, and a member of a function call or
  a reasoning item, still reach the client as an error.
- **`Unknown parameter: '<name>'.` is read like `Unsupported parameter`,** on `openai-chat` and `openai-responses`. The
  refused field or `payload_extras` setting is left out, the request is sent again once, and later requests go out
  without it. A client's unknown field used to fail every turn, and a refused `none` for thinking cost an extra call on
  every one. A one-call-at-a-time choice sent to `openai-chat` is dropped the same way and reported as lost on each
  request. A refused effort level on `openai-chat` still reaches the client.
- **A refused member the client added to the request or to a function tool no longer costs its web search.** A refused
  member of the search tool itself, or the search limit routectl writes for it, leads to a retry without the search
  instead of an error. A refused field or member of another tool, such as `local_shell`, can cost one more call before
  the same error.
- **Tools only another vendor defines are not sent to Claude.** A Chat or Responses client's `file_search`,
  `local_shell` or other tool that is not a function is left out on `anthropic-messages` targets, Bedrock Mantle
  included, and on Bedrock Invoke. A `tool_choice` that needs such a tool becomes `auto`, or is not sent when no tool is
  left. Each request counts once as `builtin_tool_unrepresentable` and logs one warning.
- **A computer tool that was not sent no longer changes what routectl remembers about it.** A success without the tool
  could lift a remembered refusal of `computer_use`.
- **An assistant turn with nothing left for Claude is left out.** A turn that held only reasoning a Claude provider is
  not sent, such as a Responses client's own reasoning item, went out as one empty text block, which Claude refuses.
  This covers the Claude API with a key or a login, Bedrock Mantle and Bedrock Invoke. Two cases still go out as before:
  a turn the client itself sent empty, and an emptied turn right after a system turn that a Messages client placed in
  the conversation (with a key, on Mantle and on Invoke).
- **A cache write a provider reports as zero stays zero.** In a stream from an Anthropic-format provider or Bedrock
  Invoke, a stated zero could read as "not reported". The usage database now stores the zero, and clients can receive it
  where the member was missing: `cache_creation_input_tokens: 0` in Messages and Chat usage, and
  `prompt_tokens_details.cache_write_tokens: 0` in Chat usage that already has that object. A count the provider does
  not report stays absent, prompt totals are unchanged, and rows already stored are not changed.
- **`provider probe` reports a config that does not load.** When the config file is there but cannot be read or parsed,
  or has a retired key or a version this build does not read, the command prints the error and exits 1, also when a
  provider is named. With `--json` the report carries it in `findings`. It used to print `no providers configured` and
  exit 0. With no config file nothing changes.
- **Two errors name only their cause.** The start-up error for models that could not be built counts and lists only the
  models a route uses. `no provider in chain supports features` names only the features that removed a target.
- **Prompt redaction covers documents on Bedrock Converse.** With `ROUTECTL_LOG_REDACT_PROMPTS=1`, traces of a Converse
  request hide document names, document and image data of any length and the titles of search results. Search locations
  and quoted text are hidden in camel case spelling too.
- **Prompt redaction covers media given as a data URI in `url` or any `*_url` member.** With
  `ROUTECTL_LOG_REDACT_PROMPTS=1`, traces show the length of a `data:` URI over 256 bytes in `url` and in every member
  whose name ends in `_url`, such as `image_url`, `file_url` and `audio_url` of a Responses client. Plain addresses stay
  visible, and "Redaction" in `docs/LOGGING.md` lists what stays readable on purpose.
- **Prompt redaction covers web search places and cited text.** With `ROUTECTL_LOG_REDACT_PROMPTS=1`, TRACE bodies hide
  `user_location`, every member of `web_search_options` but `search_context_size` and `type`, and `cited_text`,
  `encrypted_index` and `citation` wherever they stand. A Bedrock stream frame that does not decode is logged as a byte
  count. With the switch on or off, the outgoing body of a token count on a Bedrock Invoke entry shows the request it
  carries only as `<redacted len=N>`.
- **Request records lost to a failed database write now mark every time range they belong to as incomplete, after a
  restart too.** When the usage database refuses a write, for example because another process holds its lock for more
  than 5 seconds, the record is dropped and not tried again. Until now nothing in the database showed the loss.
  routectl counts these records in `ledger_gaps` with the cause `write_error` once writing works again, at the time
  each request started. `routectl usage` then calls the walk counts of a range that would have held such a request a
  lower bound. A count still waiting when routectl stops can be lost. The database schema does not change.
- **A whole Messages reply whose thinking has no signature is accepted.** routectl leaves the signature out for a model
  that does not sign, and the `anthropic-messages` and Bedrock Invoke providers of a routectl in front of it then failed
  the whole reply after the model had answered; streams worked. The reply now arrives as it does in a stream: Messages
  and Chat clients get the text and the thinking, and a whole reply to a Messages client has no `signature` the provider
  did not send. A Responses client gets everything but that thinking, as in a stream, because it could not be sent back.
- **A Chat stream with a choice that has no `delta` no longer fails.** Azure OpenAI's asynchronous content filter sends
  its results, and the end of a filtered answer, in this form.
- **A Chat reply with `null` for a member it could leave out no longer fails.** OpenCode's `deepseek-v4.1-flash`
  sometimes sends `"reasoning_details": null` in a stream, and routectl ended the stream there. Every optional member
  that routectl reads in a Chat reply, whole or streamed, may now be `null`, and the client gets the same reply as if it
  were left out. Members routectl does not read still reach a Chat client as sent, `null` included. A `null` for a
  required member, or a value of the wrong type, is refused where it was before. A Chat client's own message with
  `"reasoning_details": null` is accepted too; the provider is sent nothing for it.
- **A Responses client's own `tool_choice` reaches an `openai-responses` target as written.** A choice of an MCP tool
  was sent as a function the request does not declare, or dropped, and a choice of a hosted tool such as
  `{"type": "web_search"}` was dropped, so a call the client demanded became optional. A choice whose tool is left out
  is left out with it and counted; Bedrock Mantle, which is sent function tools alone, gets none of these.
- **A `tool_choice` that limits a turn to some tools (`allowed_tools`) is sent in each provider's own terms.** Claude
  and Bedrock Invoke targets were sent OpenAI's object as it was, and every other target dropped the list, a `required`
  one included. An `openai-responses` target now gets the list and `gemini` the names of a `required` one. Every other
  target gets the one allowed tool, forced, or a demand to call some tool; an `auto` list is left out there. The lost
  limit is counted. `openai-chat` targets do not get the list, because only OpenAI documents it there. See
  "Limiting a turn to some tools" in `docs/PROVIDER-QUIRKS.md`.
- **Some requests with such a choice were answered and can now fail,** because the choice used to be dropped: a list, or
  a Responses client's own choice of an MCP or hosted tool, on an `openai-responses` host that refuses it; a `required`
  list on a host that refuses a forced call, as DeepSeek documents for its thinking mode; and a `required` list when
  every target of the route has `forced_tool_choice` as `unsupported`, which gets HTTP 501 before a provider is called.
  Of these, only a forced `{"type": "web_search"}` has been tried with a provider: the ChatGPT login accepted it.
- **A Messages client that forbids tool calls is obeyed on Gemini.** `{"type": "none"}` was sent as mode `AUTO`, so the
  model could still call a tool. It is now sent as `NONE`.
- **Prompt redaction covers the pages of a web search and a web fetch.** With `ROUTECTL_LOG_REDACT_PROMPTS=1`, body
  traces redact the address of every page that a search found or a fetch opened, whichever provider ran it, whole and
  streamed. The same applies to the citations in stream events. Block types and positions stay visible, and so do ids;
  the id of a listed page only when it looks like one.
- **An OpenAI-compatible provider no longer gets an empty assistant turn.** An earlier turn that held only a web search,
  or other blocks such a provider has no form for, was sent with an empty `content` list. The turn is now left out. When
  it also carries tool calls, a refusal or reasoning, it is sent with `content: null`.
- **A failed web search no longer counts as proof that a model can search.** routectl took any search result in a
  reply as proof, a failed one included. Now only a search that returned results, an empty list included, or a
  positive search count proves it. A reply whose searches all failed says nothing either way.
- **A request that requires a web search no longer goes to a provider that is not sent the search tool.** A provider
  that cannot be sent the search tool used to answer such a request from memory. It is now left out, and the next
  provider in the chain that can be sent the search gets the request. When there is none, the client gets HTTP 400
  naming `web_search` before any provider is called. Token counts are not affected.
- **Gemini is no longer sent Claude's web search as a function.** Claude's `web_search_<date>` tool carries a name, so
  a Gemini model was offered a function called `web_search` that nothing could answer. It is left out and
  counted as `gemini/hosted_web_search_unrepresentable`. A client's own function of that name still goes out.
- **A token count returns the error of the provider it called.** When routectl refused a later attempt, because of a
  breaker, a rate limit or an unusable login, a count returned that refusal and the real error was lost. It now
  returns the provider's error, as message requests do, so a 503 with `Retry-After` can become that error without
  one. The same providers are called as before.
- **A refused setting that is tested again is no longer logged as not repaired.** When the request was then served
  without the setting, the log warned that it was not repaired. It now logs the repair. A refusal that expires
  during such a test is no longer forgotten by mistake.
- **A refused `payload_extras` value is taken back beside another one in `metadata`.** When a provider refuses a value
  that your `payload_extras` put into the request, routectl can restore what the client sent and ask the same provider
  once more. In a map whose keys the log masks, such as `metadata`, it did not when one of your values was new there
  and another replaced the client's own. Now it takes back the refused one and still sends the other.
- **An effort level a model refused is repaired beside an effort in `payload_extras`.** On `openai-responses` and
  `bedrock-converse` such an operator value is not sent, but it hid the client's refused level, which went out again.
- **Losing "one tool call at a time" is reported on `openai-responses` and Bedrock Mantle too.** The log and the lossy
  counters now show it there, as on OpenAI-compatible providers.
- **The warning about prompt-cache writes that nothing reads covers routectl's front marker.** With
  `supports_top_level_cache_control = false` only that marker is sent, and its unread writes were not counted.
- **A tool call cut off before `[DONE]` is no longer a normal finish.** When an OpenAI-compatible provider sent
  `[DONE]` in the middle of a tool call, with no finish reason, a client could take the partial arguments as
  complete. The stream now ends with an error, as it already did without `[DONE]`. The same applies when several
  calls arrive without an `index` and their arguments run together. Complete calls are unchanged.
- **Text and tool input in a block's opening event are no longer lost.** On `anthropic-api` and Bedrock Invoke
  streams, routectl dropped content that the provider put into `content_block_start`. The text is now sent first.
  The tool input is used when no input follows in the block's deltas.
- **One answer instead of a mix.** When a provider streams several choices, Messages and Responses clients, whose
  formats hold one answer, got them mixed together. They now get choice 0. When choice 0 has no content, they get
  another choice: the lowest one that has content by the time choice 0 or the stream ends, or else the first to send
  any after that. In that case the text can arrive in one piece at the end. Chat clients still get every choice.
- **A Responses provider's `error` event keeps its code.** When a stream ended after such an event, the client read a
  generic error. Chat and Responses clients now get the provider's code, and routing treats the error as it treats
  `response.failed`. An exceeded context window moves on to another model; when no model can take the request, or
  part of the reply was already sent, the client reads the provider's message, with HTTP 400 instead of 502 when
  nothing was sent. A usage limit with a reset time rests the account until then.
- **Long Responses streams with alternating items use less memory.** routectl kept an item's id again each time the
  item continued after another one. It now keeps it once. What clients receive is unchanged.
- **A restart keeps the result of a capability recheck.** When a learned restriction expires, one request tests it
  again. If the provider refused again, routectl waits longer before the next test, but a restart used to forget
  that and test too early. If the test passed and the reply also proved the feature works, a restart used to
  forget the proof. Both now survive a restart, as does a refused free token-count recheck. If the usage database
  could not record a result, the restriction can still return after a restart, and its next test can come earlier
  or later than it would have. For Rust users, `routectl_router::router::CapabilityLearnEvent` gains
  `evidence_class` and `settled_at`, `ProbeClearAcknowledgement` gains `admit_refusal` with a default that writes
  nothing, `routectl_router::router` gains its argument type `FieldRecheckRefusedEvent`, and `routectl_core` gains
  `RECHECK_REFUSED`.
- **A restriction on web search no longer skips a provider that is never sent the search tool.** Codex offers
  OpenAI's hosted web search on every request, and most providers are sent the request without it. A learned
  refusal or `unsupported = ["web_search"]` still moved such a provider to the end of the chain or refused the
  request. Each provider is now judged by what it would be sent. The restriction still applies when a search
  tool is sent, or when `tool_choice` requires web search.
- **An unusable reply from an Anthropic or Bedrock provider is now an HTTP 502.** When a provider answered with
  a success status but the body was not valid JSON, or the connection closed before the whole body arrived,
  the client got the error message under HTTP 200. Whole replies and token counts now fail with 502 and the
  message `upstream response could not be processed`, as OpenAI-compatible providers already did, when no other
  model answers. A Gemini Cloud Code sign-up step answered with a success status other than 200 is also a 502
  now.
- **A client's request for one tool call at a time reaches Chat and Responses providers.** A Messages client writes it
  as `disable_parallel_tool_use` in `tool_choice`, a Chat or Responses client as `parallel_tool_calls: false`. Routed to
  a provider of another format it used to be lost, and a Responses provider was even told `parallel_tool_calls: true`.
  A Responses provider now gets the client's choice, and `true` only when the client made none. A Chat provider gets
  `parallel_tool_calls: false` when the request offers tools and `tool_choice` is not `none`. Claude providers on the
  Messages format already got it. routectl does not carry the setting to Bedrock Converse or Gemini: the request still
  goes out, the reply may hold several calls, and the request counts once as `one_tool_call_not_carried`. Requests
  without the setting are sent as before.
- **A Responses client's history keeps its order on a Responses provider.** The reasoning, message and tool call
  items of one assistant turn were sent grouped by kind, so `reasoning, call, reasoning, call` went out as both
  reasoning items and then both calls. They now go out in the order the client sent them, on every sign-in type
  and also after a fallback, and items routectl forwards unread, such as custom tool calls, stay between the same
  neighbors. Reasoning items with no `id`, or sharing one, stay separate items instead of being joined. Other
  providers receive what they did before. For Rust users, `RoutectlInternal` gains `responses_item_order`.
- **NVIDIA NIM's reason for refusing a request reaches the client.** NIM answers some requests with a flat body,
  `{"code": 400, "message": "...", "type": "..."}`, and the client used to read only `upstream error (HTTP 400)`.
  On an OpenAI-compatible provider the message now follows, in whole replies and in streams, with the same
  redaction and length limit as any other provider message. Only that exact shape counts, with a `code` equal
  to the HTTP status; other bodies without an `error` object, and every 403, read as before. For Rust users,
  `routectl_core::Error` gains `with_client_detail` and `client_detail`.
- **Parallel tool calls from a Responses provider reach a Chat client in index order.** When the arguments of a later
  call arrived first, the stream showed tool call index 1 before index 0. A client that inserts calls by position, as
  the OpenAI Python library does, then merged the two into one broken call. Each earlier call that is still open is now
  announced with its id, its name and empty arguments before a later call starts. Only when a later call's arguments
  came first can a call that never gets arguments now be seen, with empty ones; in every other stream it is still
  not shown. Arguments are not delayed, and Messages and Responses clients receive what they did before.
- **A streamed refusal from a Responses upstream now reaches a Responses client.** It arrives as a `refusal`
  part of the message, with `response.refusal.delta` and `response.refusal.done` events between the part's
  opening and closing events, and is in the final `response.completed` body, as in a reply that is not
  streamed. The text used to be missing when the refusal came first or after reasoning, and was missing from
  the final body when it followed text. A refusal the upstream sends only in its final body is delivered too,
  where one with no other content used to count as an empty stream and fall back or fail. Refusal text that
  names no open message is delivered as a message of its own with no `id`; an exact repeat of it is normally left
  out. When a provider's refusal events contradict each other, all of the text is shown, in the order it came. A
  reply carries at most 4096 refusal parts; later ones are left out, with one `warn` log line.
- **A stored login that cannot be refreshed is set aside when the upstream names it invalid.** If the credentials
  file holds a newer login, the request is retried once with it. Otherwise the account reads `account_parked` and
  the request falls back, or the client gets the upstream's own 401 when there is no fallback. A token count gets
  that 401 even when there is a fallback; later ones skip the account. One request per model tests the account
  again after an hour, and a new login brings it back at once. For Rust users, `Provider`, `TokenSource` and
  `SecretStore` gain `on_credential_rejected` with a default, and `routectl_core` gains `AuthRecovery`.
- **An alias that replaces a model of the same name no longer stops startup when that model cannot be built.** With
  `outer = "x"` and `x = "good"`, requests go to `good` and never to a model named `x`, but startup refused the
  config when model `x` could not be built, for example because its credential was missing. A config reload
  refused it too and kept the previous config serving. Both now accept it. A model that cannot be built and that
  an alias really leads to is still refused, even when the alias has a working fallback.
- **When a target was called and failed, the client gets that failure, not a later target's refusal to take the
  request.** With a first target that answered 401, 429 or 503 or timed out, and a fallback that cannot carry the
  request, the client used to get the fallback's local refusal, often a 400 that clients do not retry. It now
  gets the first target's error, in either order, also when the refusal ends the request or meets the second
  attempt after a login refresh or a repair. When the target's login answered 401 and its refresh token was
  refused, that error is `credential_unusable`, which means you need to log in again. A token count
  still returns the refusal after a 501, and after a 401 or 400 that routectl recovered from when the second
  attempt was not sent. Which targets are called is unchanged, and a refusal is still returned when no target was
  called. The `chain exhausted` log line names the refusal in a new `refusal` field, and is now also written when
  routectl itself refused the last target.
- **A whole Messages reply from an OpenAI-compatible or Gemini provider puts its text before its tool calls.** The
  order is now thinking, text, tool calls, as in the usual streamed reply. Text used to come after the calls, so
  when a client sent that turn back and the next request went to an Anthropic or Bedrock provider, the
  assistant's text was left out of the history. Replies from other providers keep their text and calls in the
  order the provider sent them.
- **A whole Messages reply from an Anthropic or Bedrock Invoke provider keeps its citations and server tool counts.**
  Its text blocks stay separate, each with its own `citations`, and `usage.server_tool_use` is included, as in a
  streamed reply. The blocks used to be joined into one without citations when the reply held only text. An
  empty text block that carries nothing is left out, also as in a streamed reply. OpenAI Chat and Responses
  clients still get plain text.
- **A refusal from an OpenAI-compatible provider reaches every client, whole and streamed.** The refusal is the
  answer: a stream that holds nothing else no longer counts as empty, so it does not fall back, fail or count
  against the provider. The text used to be missing from every stream and from whole Messages replies.
  - An OpenAI Chat client gets it as `delta.refusal` in a stream, on the choice that refused, and as
    `message.refusal` in a whole reply. `finish_reason` stays what the provider sent.
  - A Messages client gets a text block of its own, before any tool call, and `stop_reason` is `refusal` with a
    null `stop_sequence`, also when the provider reported a length limit or a stop sequence. When the reply also
    holds a tool call, `stop_reason` is `tool_use`, so the client runs the call, or `max_tokens` when the
    provider reported a length limit, since the call may be incomplete.
  - A Responses client gets a `refusal` part of the message.
  - A streamed `refusal` member that is null, empty or not a string is ignored.
  - `routectl test` prints it on a line of its own that starts with `[refusal]`.
- **A refusal from a Responses provider reaches OpenAI Chat and Messages clients in their own format.** Such a
  stream used to lose the text, and one that held nothing else counted as empty and fell back or failed. It is
  now the answer, with the same `delta.refusal` for a Chat client and the same text block and `stop_reason` for
  a Messages client as from an OpenAI-compatible provider. Whole replies change place:
  - A Chat client now reads the text in `message.refusal`, where it used to be a `refusal` part inside
    `content`. `content` is the reply's plain text, or null when there is none. Code that reads the old part
    must read `message.refusal` instead.
  - A Messages client now gets a text block, where it used to get a block of type `refusal`. `stop_reason` is
    `refusal` instead of `end_turn`; beside a tool call it stays `tool_use`, or `max_tokens` after a length limit.
- **A refusal an OpenAI Chat client sends back in its history reaches every provider kind.** The `refusal` of a past
  assistant message used to reach only `openai-compat` providers. Every other kind now gets it as assistant text of
  its own, after the message's text and before its tool calls. `openai-compat` still gets the `refusal` member.
  A `refusal` part with text that a Responses client sends back now reaches every provider kind too: as assistant
  text in its own place, or as written on a Responses provider outside Bedrock Mantle.
- **A learned refusal is checked again on time.** After an upstream refuses a capability, routectl tries that
  target last until `decay_hours` have passed, then lets one request test it again. A reply that only looked as
  if the capability had been ignored used to start that wait over. Now only a new refusal does, and such a
  reply no longer logs an `observe` line for a target that already holds a refusal. Such a reply does not move
  the deadline across a config reload or a restart either. For Rust users, `ObserveOutcome` gains
  `SuppressedByNegative`.
- **A model on a Responses provider can tell that a tool call failed.** A Messages client such as Claude Code marks
  a failed tool result with `is_error: true`. The Responses API has no such field, and the result used to read
  like a successful one. Its output now starts with `Error: `, as on an OpenAI-compatible provider; a result with
  images or files gets it as a leading text item. Successful results are sent as before.
- **Tools whose names differ only by an `mcp_` prefix stay apart on a Claude login.** On a Claude login routectl
  sends client tool names with an `mcp__` prefix and restores them in the reply. Tools named `foo` and
  `mcp_foo` were both sent as `mcp__foo`, and a call to the second came back under the first one's name. Now
  both keep the prefix upstream under different names, `mcp__foo` and `mcp__foo_2`, and the client gets its
  own names back. `foo` next to a tool already named `mcp__foo` used to go out without the prefix and is now
  sent as `mcp__foo_2`. A name that would pass 128 bytes with the prefix is cut to fit, and the client still
  gets its full name back. A tool sent with `"type": "custom"` is now prefixed like one without a type, and a
  forced tool choice or earlier call that names a builtin such as `bash` keeps that name, as the builtin
  itself does.
- **A pool login comes back by itself after a start without a network.** When routectl started while a login's token
  had expired and could not be refreshed, a pool kept that login out as `credential_unusable`. It stayed out after the
  background refresh had renewed the token, until a `SIGHUP`, a new login or a restart. A model that uses the same
  login directly stayed out with it, except when an earlier background refresh had failed. Now the login serves again
  as soon as its token is renewed. See "Live recovery after re-login" in `docs/CONFIGURATION.md`.
- **A login used only through a pool counts as used by your aliases.** When an alias reached a model on a pool, the
  startup warning named the pool's entries, but `routectl doctor` said that no configured route depends on their
  login, and `/status/config`, the dashboard's Config tab ("Used by aliases") and the activation log said the same.
  All of them now follow the pool's members. A missing or expired login behind such a pool is therefore a warning in
  the doctor's `inventory` section, with the `routectl login` command to run. Which logins are used, and in which
  order, does not change.

  **Breaking: `/status/config` is now schema 7.** `referenced_by_aliases` in its `activation` rows is now also `true`
  for a login that your aliases reach only through a pool; it used to be `false` there. A script that checks
  `schema_version` must accept 7.
- **The wire check no longer reports two of routectl's own edits on a Claude login.** On a stored Claude login, a tool
  list that routectl renames and sorts for a client other than Claude Code was logged and listed in `/status/problems`
  as many unexplained changes. So was the identity line routectl adds when the client sent no `system`, and the text of
  a leading system turn it moves there. Neither is reported now. Each sorted tool is compared with itself, so a real
  change inside one is still reported, at the place the client sent it. That holds too when routectl leaves another
  tool of the list out. For Rust users, `DeclaredEdit::relocate_element` is new.
  The wire-watch report no longer sets findings inside such a tool apart as `tool sort`: they count as new. See
  "Baseline" in `scripts/wire_watch/README.md` for reports recorded earlier.
- **A login or logout made while routectl is starting takes effect.** routectl reads the credentials file once more when
  its watch of that file starts, so a restart or a `SIGHUP` is not needed, also when an upgrade of the usage database
  makes the start take minutes.

## [0.10.0] - 2026-12-17

**Any AI tool. Any model you pay for. One local gateway that keeps them working.**

routectl is a local LLM gateway. It runs on your machine and translates, routes, retries and falls back
across the providers and accounts you set up, and it shows you what is working. A harness needs no real key:
routectl requires a listener key only when it listens beyond loopback, and one is recommended on a shared or
always-on machine or behind a tunnel.

- **Connect.** Any app that speaks the Anthropic or OpenAI API, with any model you pay for. routectl
  translates between Anthropic Messages, OpenAI Chat Completions and OpenAI Responses, and handles prompt
  caching and reasoning on the way.
- **Keep working.** Routing, retries and fallback chains; pools of accounts placed by how much of each usage
  limit is left; behaviour learned from live traffic, so a provider that changes what it accepts is less often
  a failed request.
- **See and manage.** One place for logins, usage, cost, cache hits and what is failing: a dashboard,
  `routectl usage` and `routectl doctor`.

0.10.0 is the first release meant for people other than its developers. It is a large change from 0.9.0, and
a 0.9.0 config does not load: read [Upgrading from 0.9](#upgrading-from-09) first. Every change in this
release, entry by entry, is in [CHANGELOG-0.10.0.md](CHANGELOG-0.10.0.md).

### Install

- The install script, on Linux (x86_64 or aarch64, glibc 2.35 or later) and macOS on Apple silicon. It checks
  the download against the release checksums, checks the signature when cosign is installed, and prints which
  checks ran:
  `curl -q --proto '=https' --tlsv1.2 -fsSL https://github.com/meepolabs/routectl/releases/latest/download/install.sh | sh`
- Homebrew: `brew install meepolabs/tap/routectl`.
- `cargo binstall --git https://github.com/meepolabs/routectl routectl-cli`, which checks neither a checksum
  nor a signature.
- Windows x86_64: download the `.exe` from this page. There is no installer.

The [README](README.md#install) has the details.

### What is new since 0.9.0

- **One shape for every provider entry:** `format`, then `base_url` or `cloud`, then one `credential`, then
  `auth`. A config file carries a schema `version`; this release reads version 5.
- **OpenAI Responses clients** (Codex and others) are accepted beside Anthropic Messages and OpenAI Chat
  Completions, and every format reaches every other.
- **Account pools** place new conversations by account pace (how much of each usage limit is left), keep a
  conversation on one account so its prompt cache stays usable, and move it when that account is out.
  routectl polls idle subscription accounts' usage and refreshes their logins in the background.
- **Learned behaviour per provider and model:** a refused field, beta flag, sampling setting, effort level,
  thinking type or output limit is repaired, learned and applied to later requests. `routectl doctor` and the
  dashboard show what was learned.
- **A dashboard** at `http://127.0.0.1:8787/` with six views: Now, Accounts, Traffic, Models, Config and
  Doctor. It is read-only.
- **Usage and cost:** every request is recorded; cost comes from `[models.X.pricing]`, a price table
  `routectl prices refresh` downloads, or the table that ships in the binary, field by field. A price nobody
  set stays unknown, never `$0`. Every Bedrock lane, Mantle included, prices from the table's Bedrock rows.
- **Defaults that keep a session going:** the circuit breaker is on (5 consecutive failures open it for 60
  seconds), same-target retries default to 3, and a pool picks `sticky-least-loaded` unless you set
  `seat_selection`.
- **When every chain entry fails**, the client gets the most informative error (a context window exceeded
  first, then a refused request) rather than the last entry's.
- **A request too large for a model's context window** is not sent again to another chain entry on the same
  upstream model; an entry on the same model stays a fallback only when it declares a larger `context_window`.
- **Images returned by tools** reach a non-Anthropic model as images (an `input_image` on OpenAI Responses, an
  image block on Bedrock Converse), never as base64 text; where a route has no place for one in a tool result,
  it is dropped, counted and replaced by a short note.
- **Amazon Bedrock** over Invoke, Converse and the Bedrock Mantle routes, with AWS profiles, the default
  credential chain or a bearer key.
- **Releases you can install:** binaries for four platforms, a signed `SHA256SUMS`, an install script, a
  Homebrew formula and `cargo binstall` metadata.
- **Documentation for a first hour:** getting started, connecting a harness, one page per setup (API key,
  subscription, pool, Bedrock, fallback, another model), running in the background, usage and cost, updating,
  troubleshooting, a [support policy](docs/SUPPORT.md) and a bug report form.

### Messages and documentation

- Messages that point at documentation now print a link to the page for the version you run
  (`https://github.com/meepolabs/routectl/blob/v<version>/docs/<page>#<heading>`): the refusal of a config
  with an old or missing `version`, the refusal of a `[retry.classes] feature-unsupported` count, the startup
  warning for `context_management = true` without `history_reasoning = "preserve"`, and `routectl catalog`. A
  script that matches one of these messages by its full text needs updating.
- The warning `skipping Thinking blocks on replay` named a section that never existed. It now ends with what
  to do: `pin the session to one provider family if it matters`.
- Four messages say the right thing: after `routectl login` finds no config file, the skip line names
  `routectl init` (it named `routectl config init`, which does not exist); when `routectl doctor` cannot build
  a provider, its `fix:` line names the credential first; the `history_reasoning` warning names the model table
  (`[models.<name>]`), where the key lives; `routectl login --help` and `routectl doctor --help` are corrected.
- The reference pages (`docs/CONFIGURATION.md`, `docs/LOGGING.md`, `docs/PROVIDER-QUIRKS.md`,
  `docs/REMOTE-CONTROL.md`) were checked against the code and corrected. The Claude Code setup uses
  `127.0.0.1:8787` and `ANTHROPIC_API_KEY`. The heading "OpenAI chat-lane rule" is now "Which OpenAI-format
  models drop sampling settings".

### Under development, not ready to use

- Gemini subscription login (`routectl login antigravity`) and the `gemini-cloud-code` format.
- xAI (Grok) subscription login. An xAI API key on an `openai-chat` entry is not affected.
- Remote Control for Claude Code.

Their settings exist in the config and the commands. Do not depend on them.

### Not included

- External pull request #102 proposed adding an OpenAI Responses error about an invalid encrypted reasoning
  item (`invalid_encrypted_content`) to the errors routectl recognizes as a refused reasoning replay. routectl
  recognizes only error shapes it has captured from a real upstream, and none has been captured for this one,
  so it is not in this release. Such an error reaches the client as the upstream sent it.

### Tested in the release run

The release run of 2026-12-18 ran Claude Code 2.1.341, Codex 0.177.1, Hermes Agent v1.0.2 and pi 1.9.1
through routectl against real providers, on commit `644b0aff0`, the commit this release is built from: 820
planned cells, PASS 597, FINDING 71, FAILED 14, TIMEOUT 1, NOT_RUN 137. A re-run on the same commit and
binary ran 62 selected cells: the 54 on DeepSeek, OpenAI Chat format, that did not run or timed out, the one
cell with the new finding, and the 7 that failed on NVIDIA NIM. It ended PASS 61, FAILED 1 (the provider's rate
limit); the table below stays as the release run reported it. Per provider, over every harness:

| Provider | Lane | Verdict | Covered | Outcomes |
|---|---|---|---|---|
| DeepSeek, OpenAI Chat format | `openai-compat.deepseek` | partial | 35 of 89 | PASS 35, NOT_RUN 53, TIMEOUT 1 |
| DeepSeek, Anthropic Messages format | `anthropic-api.deepseek` | new-findings | 32 of 32 | PASS 31, FINDING 1 |
| opencode Go (provider) | `openai-compat.opencode` | clean | 32 of 32 | PASS 32 |
| OpenRouter, paid models | `openai-compat.openrouter-paid` | clean | 27 of 27 | PASS 27 |
| Claude subscription account | `anthropic-api` | clean | 81 of 81 | PASS 59, FINDING 22 |
| Claude subscription account, front proxy | `anthropic-api.front-proxy` | clean | 18 of 18 | PASS 18 |
| ChatGPT subscription account | `openai-responses` | partial | 80 of 81 | PASS 80, FAILED 1 |
| AWS Bedrock, Invoke | `bedrock-invoke` | partial | 96 of 99 | PASS 73, FINDING 23, NOT_RUN 3 |
| AWS Bedrock, Converse | `bedrock-converse` | partial | 92 of 98 | PASS 69, FINDING 23, FAILED 6 |
| AWS Bedrock, Mantle | `bedrock-mantle` | clean | 95 of 95 | PASS 93, FINDING 2 |
| Gemini subscription account (under development) | `gemini-cloud-code` | not-tested | 0 of 81 | NOT_RUN 81 |
| Ollama | `openai-compat.ollama` | clean | 27 of 27 | PASS 27 |
| OpenRouter, free models | `openai-compat.openrouter` | clean | 27 of 27 | PASS 27 |
| NVIDIA NIM | `openai-compat.nim` | partial | 26 of 33 | PASS 26, FAILED 7 |

clean means every planned cell ran and none showed a problem not already known (a FINDING can be a known
one); partial means some cells did not run to the end; new-findings means a cell showed a new problem (that
cell passed in the re-run); not-tested means no cell ran. [Tested models](docs/TESTED_MODELS.md) has each
harness on each provider, why each row that is not clean is not, and the re-run.

### Config keys removed or renamed since 0.9.0

routectl refuses a config that still carries any of these keys, and the message names the key and what
replaces it. [Retired config keys](docs/CONFIGURATION.md#retired-config-keys) has the message for each.

- Top level: `[log]` (`trace_headers`, `trace_body_bytes`, `redact_prompts`; now environment variables),
  `[registry]` (prices; now `[models.X.pricing]`), `[bedrock]` (`allowed_betas`, `allowed_body_fields`).
- `[server]`: `strict_translation`, `allow_disable_fallbacks`.
- `[usage]`: `enabled`.
- `[retry]`: `retry_on_429`, `retry_on_5xx`, `retry_on_network`, `retry_allowlist`, `retry_denylist` (now
  `[retry.classes] <class> = <n>`).
- `[models.X]`: `selectable`, `supports_adaptive_thinking`, `effort_levels`, `max_thinking_budget`,
  `additional_request_fields`, `reported_model`, `visible_routectl_provider`.
- `[providers.X]`: `kind`, `api_key_ref`, `auth_kind`, `allowed_betas`, `max_thinking_entry_bytes`, `region`,
  `api_shape`, `creds`, `anthropic_beta`, `unsupported_features`, `seat_selection` (now on `[pools.X]`).
- `[pools.X] seat_selection = "round-robin"`.

Keys that were added after 0.9.0 and retired before this release (`[calibration]`, `[seat_quota]`, `[trim]`,
`[fidelity]`, `[wire_check]`, `[cache_pricing]` and others) are refused the same way and are listed on the same
page.

### Upgrading from 0.9

1. **A 0.9 config does not load.** It has no `version` line, so routectl refuses the file as a whole before
   it looks at any key, and the message names no key:

   ```
   error: config version missing; v5 required. Move the old file aside, run `routectl init` to write a new one, and see https://github.com/meepolabs/routectl/blob/v0.10.0/docs/CONFIGURATION.md#config-schema-version-version for the current schema. Nothing was written.
   ```

   Move the old file aside, run `routectl init` to write a new one, and carry your settings over by hand.
   Nothing converts a 0.9 file, and `routectl config migrate` is gone.
2. **The fast path:** `routectl init`, or the shipped example (`routectl config example`), then
   `routectl config check` on the result. A setting you carry over that this release retired is refused with
   a line naming the key and its replacement; the list is above.
3. **`routectl provider add` takes `--format`, `--auth` and `--login`** instead of `--kind`, and
   `--region` for Bedrock.
4. **Configs that are now refused:** a provider key its format does not take, a `base_url` that is not a plain
   URL, a pool whose members do not share format, destination, auth, login vendor and cloak settings, and every
   retired key above.
5. **Readers of `/status` change:** the aggregate `GET /status` no longer carries the usage panel (read
   `GET /status/usage`), and several panels changed their fields and schema numbers. The dashboard is their
   reader; a script that reads them may need updating. None of this is promised to stay put before 1.0.
6. **Logins and the usage database carry over.** Stored logins stay in `credentials.json` in the config folder
   and need no new sign-in. The first start upgrades the usage database in place and keeps your history; it
   copies the old file aside first (`usage.db.pre-v<N>-<time>.bak`). On macOS and Windows the config folder is
   now `~/.config/routectl` (`%USERPROFILE%\.config\routectl`): move your files there; routectl moves nothing
   and says so. An upgrade never restarts a running routectl.

## [0.9.0] - 2026-06-18

### Added

- **Per-request usage accounting** (`[usage]` block + `routectl usage` CLI). The new `routectl-usage` crate writes one row per request to a local WAL-mode SQLite ledger (mode 0600) off the hot path; a usage-subsystem failure never affects serving.
  - `routectl usage` reports per-model-per-window aggregates (today / week / month / all-time, or `--since/--until`), humanized (K/M/B); `--detail` adds time-to-first-token p50/p95, throughput tok/s, and the cache-write 5m/1h split.
  - Query-time cost from a `[registry."<glob>".pricing]` table; subscription rows show `n/a (subscription)`. Config: `enabled`, `db_path` (restart-only), `retention_days`.
- **OAuth credential seat pools.** `routectl login --label <name>` registers named seats; a bare `oauth://<provider>` with more than one seat expands into one dispatch target per seat (each with its own breaker state), ordered by `seat_selection` (`fill-first` / `round-robin`). Re-expands on credentials hot-reload. Single-seat and non-oauth refs are unchanged.
- **Managed Claude Code identity on the Anthropic OAuth egress.** For requests that lack one, injects the canonical identity system block, mints a stable per-seat `x-claude-code-session-id`, synthesizes `metadata.user_id`, and auto-injects the Claude Code `anthropic-beta` floor. The billing-header checksum is re-signed over the final bytes; genuine Claude Code requests pass through unchanged.
- **Codex `session-id` header** on the ChatgptOauth egress (closes a backend correlation gap; never logged).
- **Anthropic unified-quota / overage observation** on the OAuth path: tolerant parse of `anthropic-ratelimit-unified-*`, a WARN on entering overage and INFO on recovery, surfaced in the `routectl usage` quota line. A missing or malformed header never fails a request.
- **Per-model `reported_model`** -- pin the `model` echoed to clients to a fixed label, independent of alias or fallback target (#53, thanks @juukas).
- **Per-model `visible_routectl_provider`** (default `true`) -- set `false` to drop `routectl_provider` from a model's responses.
- **OpenAI file / PDF parts** are translated to native document blocks on Anthropic / Bedrock-Converse (and `InputFile` on openai-responses); untranslatable shapes are re-emitted verbatim so the upstream errors cleanly.
- **Graceful shutdown** -- SIGTERM/SIGINT drains in-flight streaming responses (20s deadline) instead of severing them.

### Changed

- **BREAKING: the response `model` field now echoes the client-requested alias**, not the upstream's internal id (e.g. no longer `deepseek-chat`). Pin it with `[models.X] reported_model`; usage and cost accounting still key off the real upstream.
- **Upstream-failure WARN messages** normalized to stable literals (`upstream auth failed` / `upstream error`) with structured fields, so log filters keyed on the message string are reliable across egresses.
- **Dependency + CI maintenance** -- cargo deps and pinned GitHub Actions bumped; cargo-deny allows BSL-1.0 (xxhash-rust).

### Fixed

- **Claude 4.x `temperature` + `top_p`**: the Anthropic-shape egresses emit `top_p` only when no `temperature` is set, fixing a hard 400.
- **OpenAI top-level `reasoning_effort`** is promoted into canonical `reasoning.effort` at ingress, so it triggers thinking on Claude / Bedrock instead of leaking into the body.
- **`content_filter` -> `refusal`**, and empty tool arguments render as `{}` (not `null`) on the Anthropic-ingress render.
- **OpenAI schema gaps**: bare-string `stop`, `refusal`, and `logprobs` preserved; cache-read tokens surfaced as `prompt_tokens_details.cached_tokens`.
- **Upstream error `type` / `code` / stop-reason** threaded through to the client; 503 / 529 map to `overloaded_error` on both dialects.
- **Foreign-shaped thinking signatures** are dropped on the Anthropic egress instead of forwarded as an invalid signature.
- **Exact effort-to-budget table** replaces the proportional estimate; openai-responses converts a budget-only request to the nearest effort level.
- **Tool-call ids** sanitized to the Anthropic charset at every emit and correlation site, injectively -- two distinct source ids never collapse onto one wire id.
- **Assistant `tool_calls`** re-emitted as native tool-use on Converse and openai-responses, so multi-turn tool loops no longer break.
- **openai-compat wire-lift** shapes corrected for strict hosts (json_schema `name`, stray `cache_control`, thinking-only turns, unrepresentable blocks, dropped `is_error`).
- **openai-compat egress fidelity**: text-only `tool_result` collapse, Anthropic `metadata` blocked, `max_completion_tokens` restored for o-series / gpt-5.
- **gpt-5 chat models** keep sampling params; the HTTP client gains a connect timeout.
- **openai-responses egress** hardened: reasoning replay under `store=false`, a redacted-blob leak, atomic cookie-jar write, billing-drop WARN ordering, and the non-streaming output cap.
- **openai-compat RawThinkTag stream** recovers terminal usage and mid-stream errors via a shared error mapper.
- **Anthropic egress**: orphan-effort invariant, billing re-sign scope, and an SSE undeserializable-payload fallback.
- **Anthropic ingress**: unified error mapping, a `message_start` before an empty `message_stop`, object-form tool args, and upstream-attributed mid-stream failures.
- **Router hardening**: strict `[server]` / `[auth]` keys, alias-glob validation, zero-cap-as-unset, IPv4-in-IPv6 SSRF canonicalization, breaker closes on the first chunk, and the original upstream error preserved on a retry refusal.
- **Audit batch**: adaptive-thinking with a forced `tool_choice` no longer 400s, `response.incomplete` is terminal, n>1 stop-sequence false positives fixed, think-tag flush at stream end, and a 300s idle-read timeout.
- **Low-severity batch**: terminal `output_tokens` default, opaque-block close, cache eviction-on-lookup, Bedrock decode recovery, and an empty `toolResult` on Converse.

### Security

- **Claude Code billing-attribution block stripped on every egress, including anthropic-api** (all auth kinds, hosts, and entry points -- the canonical `system`, the legacy `Role::System` lift, and the OAuth identity path), so its client fingerprint never leaks to any upstream.
- **Bedrock** no longer forwards client metadata; 403s return only the IAM action (not the principal ARN or account id); other error bodies are capped and sanitized.
- **TRACE / DEBUG redaction widened** to file payloads, document citations, response headers, AWS signing-token / cookie headers, and Bedrock inline `source.bytes`; the sweep is hardened against absent keys.
- **Listener auth**: empty / whitespace tokens rejected at startup; the OAuth HTTP client is built identity-neutral; the stdin login read is bounded.
- **Internal-reference guard**: a checked-in ID scanner + pre-commit hook + CI gate block planning identifiers from committed code and messages.

### Documentation

- Reference-drift sweep across `README`, `ROADMAP`, `CLAUDE.md`, and `docs/*`: added the `routectl-usage` crate to the maps, documented the seat-pool / `--label` workflow, the `routectl usage` CLI, `reported_model`, and `visible_routectl_provider`, and corrected log-shape, config-key, and fix-site references.

## [0.8.0] - 2026-06-07

### Added

- **Config-overridable identity defaults (codex + anthropic egresses).** Compiled identity-header defaults fire on zero-config; operator `header_extras` overrides any key.
  - Merge order in `build_headers`: auth headers (never overridden) -> compiled defaults -> `header_extras` -> per-request UUIDs (always win).
  - `chatgpt-oauth`: emits `originator`, `x-openai-internal-codex-residency`, `version` from pinned constants.
  - `oauth-bearer` anthropic-api: emits `x-stainless-*`, `x-app`, `anthropic-dangerous-direct-browser-access` (dynamic OS/arch); `user_agent` defaults to `claude-cli/<version>` when unset.
  - Superseded `OpenAiResponsesConfig` fields (`session_id`, `installation_id`, `originator`) are now auto-generated or carried via `header_extras`.

- **codex CLI client-header parity (chatgpt.com surface).** The `openai-responses` codex egress and its OAuth refresh client present every required codex CLI client header, fixing sessions the upstream rejected within minutes and required re-authentication to recover.
  - New `routectl-core::codex_fingerprint` module: single source of truth for the codex `User-Agent`, the `originator`/residency defaults, and the process-global `x-codex-window-id`.
  - Per-request headers stamped: `version`, `session-id`, `x-codex-installation-id`, `x-codex-window-id`, `thread-id`, `x-client-request-id`.
  - `session_id` is per-credential: persisted on the `credentials.json` token record, minted on `routectl login codex`, lazy-backfilled into older records, preserved across refresh.
  - Static identity headers ride the config-overridable defaults above (overridable via `header_extras`); `thread-id` / `x-client-request-id` are a fresh UUIDv4 per turn.
  - Pinned codex version and the client-header contract are documented in `docs/PROVIDER-QUIRKS.md`.

- **`bedrock-mantle` bearer-token auth on the `openai-responses` provider.** New `auth_kind = "bedrock-mantle"` replaces the prior `NotImplemented` stub.
  - Unlocks AWS Bedrock GPT-5.5 (and future Mantle-hosted Responses models) with no new provider kind.
  - Wire shape is verbatim OpenAI Responses, so request assembly, the SSE state machine, decoding, and the URL builder are reused unchanged.
  - Only delta is the bearer source (typically `env://AWS_BEARER_TOKEN_BEDROCK`); the `/openai/v1` prefix lives in `base_url`.

- **Hot-reload of `credentials.json` and `config.toml`.** A single watcher on the parent directories (`IN_CLOSE_WRITE`/`IN_MOVED_TO`, 250ms debounce) plus a `SIGHUP` escape hatch feed one reload coordinator.
  - Parse-validate-or-keep-old: an invalid write logs a WARN with the parse error and keeps the current config; only successful parses swap in.
  - Hot-reloadable: `[providers]`, `[models]`, `[aliases]`, `[retry]`, `[bedrock]`, and `credentials.json`.
  - Restart-required (emits a diff-WARN on change): `server.host`, `server.port`, `server.auth`, `server.max_body_bytes`, `[log]`.
  - Circuit-breaker counters, RPM buckets, the OAuth token cache, and per-provider refresh mutexes survive the reload.

- **`[server] max_body_bytes`, per-model `max_output_tokens`, and raised internal caps.**
  - `max_body_bytes`: request-body cap, default 32 MiB (was a hardcoded 4 MiB); returns 413 above the cap.
  - `max_output_tokens`: caps the injected `max_tokens` on the Anthropic-shape egresses (`anthropic-api`, `bedrock-invoke`) when the caller omits it. Resolution: `request.max_tokens` -> `[models.X] max_output_tokens` -> `64000` baseline. Other egresses forward omission cleanly.
  - Caps raised for parallel-tool-fanout / long conversations: anthropic ingress tool-call index 64 -> 4096, openai-responses output-block count 512 -> 4096, anthropic-api thinking-cache entries 1000 -> 10000.

- **Per-provider `max_thinking_entry_bytes` knob** (`[providers.X]` of `kind = "anthropic-api"`). Tunes the per-entry byte cap on the `context_management` thinking-cache.
  - Range 1 KiB to 4 MiB, default 1 MiB; zero falls back to the default with a WARN; over-ceiling clamps with a WARN.

- **Startup WARN when `context_management = true` without `history_reasoning = "preserve"`.** The two are complementary on non-Anthropic anthropic-api endpoints (DeepSeek `/anthropic`, vLLM, LM Studio); without `preserve`, the next turn 400s on missing thinking. The WARN fires once at startup instead of per dispatch.

- **`max_completion_tokens` -> `max_tokens` translation (OpenAI Chat ingress).** o-series / gpt-5+ clients send `max_completion_tokens`, which the canonical request lacked, so it was silently dropped. It is now renamed before deserialization (`max_tokens` wins if both are present).

- **`role: "developer"` support (OpenAI Chat ingress).** The system-voice successor `developer` role is rewritten to `system` before deserialization, so it flows through the system-message lift instead of failing with a 400.

### Changed

- **`Error::Internal` added to the error taxonomy** for unexpected runtime failures (serialization bugs, socket / serve-loop IO, impossible states).
  - Six sites that misused `Error::Config` for non-config failures are reclassified.
  - The HTTP mapping returns a generic `internal error` to clients while logging detail at ERROR; `Error::Config` is now documented as configuration-validation-only.

- **Default retry jitter is now 50ms** (`RetryPolicy::default().jitter_ms`, was 0), giving retry spread out of the box.

- **`context_management` thinking-cache per-entry cap raised 256 KB -> 1 MiB.** The 256 KB cap rejected writes on full-budget Opus 4.6/4.7/4.8 turns (~328 KB at 65k thinking tokens); 1 MiB gives ~3x headroom. Tune down via `max_thinking_entry_bytes`.

- **`context_management` thinking-cache TTL is now sliding.** Each hit refreshes `expires_at` to `ttl-from-now` (matching Anthropic / DeepSeek prompt-cache semantics); idle entries still die after the 60-minute window.

- **Internal:** structural decomposition and shared-helper extraction across the bedrock and anthropic-api modules (shared eventstream framing driver, hoisted HTTP/header helpers, request-builder split, consolidated identity module, unified provider seam naming, test-builder dedup into `routectl-core`) -- no behavior change.

### Fixed

- **Bedrock Converse `stop_sequence` round-trip.** The request always declares `["/stop_sequence"]` in `additionalModelResponseFieldPaths`, and routectl reads the matched literal back (gated on `stop_reason == "stop_sequence"`) on the non-streaming and streaming paths. A schema-drift DEBUG fires when the stop reason indicates a match but the field is absent.

- **anthropic-api effort caps no longer bypassed via `provider_extras`.** `merge_provider_extras` overwrote the clamped `output_config.effort` with the raw caller value, so a client could ship an unclamped effort (e.g. `max`) despite a declared `effort_levels`. The post-merge seam now re-clamps `output_config.effort` (sibling sub-keys untouched). Affects `anthropic-api` and `bedrock-invoke`.

- **anthropic-api: probe `thinking` 400, `signature: null`, and openai-compat envelope leak.**
  - Claude Code probes (`max_tokens` 48-128) 400'd because legacy thinking derived a budget with no floor; `thinking` is now dropped with a WARN when `max_tokens` cannot fit a >=1024 budget plus content, instead of mutating the caller's `max_tokens`.
  - A reasoning detail with no signature rendered `signature: null` (rejected on a mid-conversation provider switch); the field is now omitted when absent.
  - openai-compat envelope fields (`object`, `system_fingerprint`, `cost`, top-level `role`) and usage sub-bags are filtered at the openai-compat parse seam so they stop leaking onto Anthropic-shape responses.

- **`count_tokens` body allowlist drops `metadata`.** `/v1/messages/count_tokens` 400'd on `metadata` ("Extra inputs are not permitted"); it is removed from the allowlist (`output_config` is documented as accepted but token-count-irrelevant).

- **anthropic-api: opaque-block stop sentinel and dropped-reasoning WARN.** A degraded opaque (unknown-type) block that overflowed the capture cap after its `content_block_start` left an unclosed block; `content_block_stop` is now emitted unconditionally. A structured WARN fires when `emit_reasoning_blocks` drops non-`anthropic-claude-v1` `reasoning_details`.

- **anthropic-api `allowed_betas` enforced on the `anthropic-beta` header.** The allowlist applied only to the (stripped-before-send) body field, so the header the upstream inspects carried the unfiltered list. Header and body now share one predicate.

- **OpenAI ingress: tool_use double-render, system `cache_control` loss, stop-sequence strip.**
  - tool_use parts are stripped at the OpenAI render seam when `tool_calls` is present, so Chat clients stop receiving duplicate tool_use blocks (Anthropic paths untouched).
  - Parts-form system messages now emit `SystemContent::Blocks` when a block carries `cache_control`/citations, instead of flattening to plain text.
  - The internal `matched_stop_sequence` field is stripped from every choice on both render paths.

- **anthropic ingress: streaming usage and finalization.** The closing `message_delta` now defaults a missing `prompt_tokens` to 0, attaches usage only when populated, early-returns from the error-eos path once finished, drops a JSON-null `output_format`, and builds the non-streaming usage object incrementally (no more null cache-usage fields).

- **openai-compat: mid-stream errors and hardened lifts.** A mid-200 error envelope now reports as an upstream error (not a chunk-deserialize error); a JSON-null usage sub-bag no longer blocks the usage lift; a `tool_result` without `tool_use_id` hard-fails (matching anthropic-api); the reasoning-strip WARN catches the `Thinking` part shape; and streamed `reasoning_details` increment `detail_index` per block.

- **openai-responses: signature passthrough, cancel semantics, reasoning logging.** The Anthropic-shape signature is forwarded into `encrypted_content` only when the source format matches; `response.cancelled` and a payload-less `response.completed` surface as upstream errors; dropped non-`openai-responses-v1` reasoning is summarized in one DEBUG.

- **bedrock-converse: forward text documents and envelope `reasoning_details`.** Text-source documents are normalized to base64 instead of dropped; unmapped/missing media types log on drop; the egress emits `ReasoningContent` for `anthropic-claude-v1` details (skipping unsigned blocks Bedrock rejects) and no longer emits an orphan `cachePoint` for an empty system block.

- **bedrock: reserve `x-amz-*` headers and sign the User-Agent.** An operator `header_extras` `x-amz-*` entry could desync the SigV4 signature, so the prefix is now reserved. The UA is inserted pre-sign (SigV4-signed and trace-visible); a chunk frame missing its `bytes` field is skipped with a WARN instead of killing the stream.

- **router: half-open breaker probe slot released on all exits.** Several dispatch exits (probe fast-fail, auth-refresh failure/success, retry-without-fallback, non-fallbackable client errors) returned without recording an outcome, leaking the single probe slot and pinning the breaker open until restart. A no-debit slot release now runs on every such exit, and the gate runs inside the retry loop in `stream`/`count_tokens` to match `complete()`.

- **router: 429 non-retryable when excluded from fallback; operator beta floor and `header_extras` preserved.** The 429 retry arm is now gated on fallbackability like the 5xx arm; a model-level `anthropic-beta` rides a separate operator-floor field (re-added after the `allowed_betas` filter instead of being dropped); and `apply_layered_overlays` preserves the composed `header_extras` map across the `routectl_internal` rebuild.

- **factory: dedup bedrock credential probe on the failure path; WARN on the bedrock-mantle region pin.** Sibling Bedrock models no longer re-run the SSO probe after one fails (the failure path now consults `provider_failed`); the `us-east-1` bedrock-mantle endpoint fallback now WARNs so other-region operators are not silently misdirected.

- **auth: close the OAuth reload/refresh race; bound the login read.** A generation counter lets a stale refresh detect a concurrent `reload_from_disk` and discard its result; the unbounded login-line read is replaced with a bounded `read_line` loop.

- **file-watch: suppress the misleading Remove WARN on atomic rewrites.** Atomic-rewrite editors issue Remove + Create in one batch; the handler now matches the sibling Create/Modify by basename and emits a DEBUG breadcrumb instead of "watched file was removed". Lone Remove events keep the WARN. (#38)

- **build: the `openai-responses` feature now declares `dep:chrono`** (previously it built only when a sibling feature pulled `chrono` in).

### Documentation

- **Reference-drift sweep** across `CONFIGURATION.md`, `CODEMAP.md`, `ARCHITECTURE.md`, `LOGGING.md`, `PROVIDER-QUIRKS.md`, and `WIRE-GOTCHAS.md`: the bedrock framing driver, the two-tier retry resolution and per-error-class caps, the bedrock `api_shape` selector, the 256-char WARN body-excerpt cap, 6 reasoning dialects, the 300s OAuth refresh lead, per-provider runtime gates, config-show secret redaction, the non-loopback-bind auth requirement, and the per-direction header-trace policy. Each verified against the cited code.

- **New `[server]` knob docs** in `CONFIGURATION.md`: `max_body_bytes` and `allow_disable_fallbacks` (plus its `x-routectl-disable-fallbacks` header), and the per-model `max_output_tokens` resolution chain.

- **Replay harness recast** around a local-only fixture corpus: `REPLAY-FIXTURES.md` is now a format reference, the "Adding a replay fixture" flow collapses to 5 steps, and the capture script stamps the workspace version into fixture metadata.

### Security

- **Eventstream payload logging gated behind TRACE on both Bedrock decoders.** The Converse decode-error path and `contentBlockStart` handler logged decoded, upstream-controlled output (possible prompt-derived secrets/PII) at WARN/DEBUG; both now log only the 12-byte prelude (or top-level key list) and gate the full payload behind TRACE, matching the Invoke decoder.

- **Bearer JWT redacted from the outgoing-headers TRACE.** `routectl-core::log_safe` emitted `Authorization: Bearer <jwt>` verbatim, exposing live access tokens. The fix lives at the lowest trace layer (all four providers covered); `Authorization`, `x-api-key`, and `proxy-authorization` values are masked while names are preserved.

- **Cloudflare cookie jar on the chatgpt.com client.** The `openai-responses` provider attaches a persistent jar (default `~/.config/routectl/cookies/chatgpt.json`, mode 0600, `ROUTECTL_COOKIE_FILE`-overridable), allowlist-filtered to Cloudflare service-cookie names so account/session cookies never hit disk.

- **OAuth refresh tracing with `sha256[0:8]` hashes.** Pre-POST, success, and failure events emit grant type, status, and hashed-token correlation; token values are never logged, failure events omit body excerpts (some endpoints echo `refresh_token`), and a canary test pins that no echoed token leaks.

- **Upstream error bodies sanitized against log-line forgery.** Upstream-controlled 4xx/5xx bodies and the forward-compat SSE `content_block.type` were logged without control-char filtering (CR/LF/ANSI could forge log lines); openai-compat, openai-responses, bedrock, the shared DEBUG full-body helper, and the SSE block-type capture now filter them.

- **Secret-ref values redacted from error messages.** `SecretRef::parse` and the listener-token resolver embedded the raw reference in error strings; they now report only a validated scheme prefix (or, for listener tokens, the entry position).

- **Operator `header_extras` cannot override codex client headers** on the ChatGPT-OAuth path, keeping the client-header contract intact.

- **Per-entry size bound on the anthropic-api thinking cache.** Oversized writes are rejected with a WARN (the next turn recovers as it would on a TTL eviction), preventing unbounded LRU growth. Truncation was rejected -- it would corrupt the opaque continuity signature on Anthropic thinking blocks.

## [0.7.0] - 2026-05-30

The v0.7 release: routectl-managed OAuth login (Anthropic + Codex)
with runtime refresh and one-shot 401 recovery, claude-code as a
first-class gateway client, forward-compat for unknown Anthropic SSE
block types, server-side emulation of the context-management beta
for non-Anthropic anthropic-api endpoints, and a BREAKING refactor
moving model reasoning capabilities from per-provider floors to
declarative per-model fields.

**Responsible use.** Anthropic publishes a gateway pattern at
<https://code.claude.com/docs/en/llm-gateway> for first-party
deployments. routectl's `oauth://anthropic` ref and gateway support
are for personal-use proxying with the operator's own subscription
token; per the Anthropic Agent SDK overview, claude.ai OAuth tokens
may not be embedded in third-party products. routectl does not
support or condone gateway usage beyond what the upstream provider
permits and does not vouch for whether a particular credential is
permitted to be used a particular way -- read the upstream
provider's terms before pointing routectl at production traffic.
See [`docs/CONFIGURATION.md`](docs/CONFIGURATION.md) "claude-code as
a gateway client" for the operator setup, and the README
"Responsible use" section.

### Added

- **routectl-managed OAuth client** (Anthropic + Codex).
  - `routectl login <provider>` runs PKCE through a loopback callback, persists tokens atomically to `~/.config/routectl/credentials.json` (chmod 0600, tempfile + fsync + rename).
  - New `oauth://<provider>` SecretRef resolves at request time through a `CompositeStore`.
  - `--print-url` headless flow on Anthropic; rejected for Codex (no headless paste-back; SSH operators port-forward 1455).
  - `routectl whoami` reports stored token expiry.
  - `SecretToken` newtype zeroizes on drop with a redacted `Debug`.

- **OAuth runtime refresh + 401 recovery.**
  - Lazy refresh at egress: `oauth://` resolution checks near-expiry (300s lead -- matches the codex CLI 5-minute refresh window), acquires a per-provider mutex, double-checks under the lock so concurrent gets collapse to one refresh per window, persists atomically.
  - New `Provider::on_auth_failure` hook lets a 401 force-rotate the token and retry the same provider once.
  - New `routectl logout <provider>` and `routectl refresh <provider>` ops subcommands.
  - Migration: replace `env://ROUTECTL_ANTHROPIC` with `oauth://anthropic` after running `routectl login anthropic` once.

- **claude-code as a first-class gateway client.** Implements the Anthropic-published gateway contract for Anthropic Messages, so claude-code with `ANTHROPIC_BASE_URL=http://routectl` works without silent capability downgrades.
  - New per-provider `forward_client_headers: Vec<String>` opt-in for `x-claude-code-*` attribution headers (defaults to drop).
  - New `POST /v1/messages/count_tokens` proxy with an explicit 8-field body allowlist (first-target-only dispatch -- tokenizer correctness; no fallback walk).
  - `GET /v1/models` skips alias keys with `*` so the picker does not show unroutable globs.
  - New per-dialect `ErrorEnvelopeShape::{Anthropic, OpenAi}` so each ingress emits its native error shape.
  - New `Error::NotImplemented(provider, op)` maps to 501 (covers `count_tokens` on Bedrock today).

- **Server-side emulation of `context-management-2025-06-27`.** New per-provider `context_management: bool` on `[providers.X]` of kind `anthropic-api` (default false).
  - When true, routectl caches thinking blocks observed in upstream responses (bounded LRU at 1000 entries + 60-minute TTL, keyed by `(provider_id, tool_use_id)`), re-injects them on next-turn requests per the `clear_thinking_20251015` keep policy, and strips the beta header + body field on egress.
  - Unblocks Anthropic-API-shaped upstreams (e.g. DeepSeek `/anthropic`) that demand thinking echoback but do not implement the beta natively.
  - Composes with `history_reasoning`: strip on canonical messages first, inject on wire last.

- **Forward-compat for unknown Anthropic SSE block types.**
  - `Other(Value)` catchalls on three strict-tagged enums (`SseEvent`, `SseContentBlockStart`, `SseDelta`) plus `OpenBlockKind::Unknown` in the SSE state machine, so an unrecognized `content_block.type` no longer crashes the stream and walks the fallback chain.
  - A `#[serde(skip)] opaque_events` carrier on `ChatChunk` captures the upstream event bytes (value-preserving / semantically lossless for valid JSON); the matching Anthropic ingress re-emits them so strict clients (citation links, search-status UI) see the full upstream wire.
  - Bounded caps (256 KB / 10000 deltas per block) downgrade overflow silently with a WARN.
  - Bedrock-Invoke inherits the fix free; Bedrock-Converse streaming forward-compat is a separate task.

- **Per-provider `unsupported_features` filter + cross-alias resolution.** Operator-declared list on `ProviderRuntimePolicy`.
  - The router strips date suffixes from request `tools` to derive feature keys and removes providers whose declared list intersects request features BEFORE dispatch.
  - Eliminates wasted Bedrock round-trips for `web_search_*`-bearing requests; when the filter eliminates every provider the request fails 501 instead of cascading 400s.
  - Cross-alias resolution lets a chain entry reference another alias key (not just a model nickname); cycle detection runs at startup with a runtime depth cap of 8.

- **`probe_max_tokens` fast-fail on 429 / 529.** New `[retry] probe_max_tokens` knob (default 1, 0 disables).
  - claude-code's `max_tokens=1` availability probes used to walk the full fallback chain on rate-limit; a request with `max_tokens <= probe_max_tokens` now skips retry AND fallback on 429/529 and returns the status immediately.
  - Other errors keep the normal retry / fallback path; real requests above the threshold are unaffected.

- **`[log]` config block** for runtime knob fallbacks.
  - `trace_headers`, `trace_body_bytes`, `redact_prompts` gain a config-side default.
  - Resolution per knob: env wins when set, then `[log]` if set, then the hardcoded default.
  - `ROUTECTL_LOG` stays env-only because it must reach the tracing subscriber before config loads.

- **Opt-in 4-direction HTTP header tracing** (`ROUTECTL_TRACE_HEADERS=1`).
  - Emit headers on all four hops -- ingress in/out, egress in/out -- routed through the existing `log_safe` redaction so bearer JWTs and API keys are masked.
  - `scripts/capture_fixtures.sh` consumes the new format.
  - `docs/DEVELOPMENT.md` documents the toggle.

- **Stream-error terminator emission.** When an egress stream errored mid-stream, the ingress used to drop the SSE channel without a terminator; multi-turn SDKs interpret the silent disconnect as truncation and retry up to 5 times.
  - Both ingress dialects now emit a dialect-appropriate terminal event before closing (Anthropic `event: error`; OpenAI `data: {"error":{...}}` then `data: [DONE]`).
  - Errors forwarded to clients are sanitized via `sanitize_stream_error_for_client`: only `upstream stream error (HTTP <status>)` reaches the wire so per-tenant existence hints stay out of the client-visible payload.

### Changed

- **anthropic-api egress: STRIP unsigned `thinking` blocks instead of REJECTing.** The 400-on-missing-signature check broke cross-provider fallback (a turn handled by deepseek with its own signature format, then a turn that walks to Anthropic) and SDKs that drop `signature` on serialization.
  - `validate_replay_invariants` -> `normalize_replay_invariants`, returning `Cow<'a, [Message]>` so unmodified requests pay zero clone cost.
  - `history_reasoning = "preserve"` opts a model out of the strip (required for upstreams like DeepSeek `/anthropic` that demand unsigned thinking echoback).
  - One structured WARN fires per request when stripping occurs; block content is never logged.

- **Effort clamping is now uniform across all egresses** when `effort_levels` is non-empty.
  - Anthropic-API and Bedrock now consult the model's declared `effort_levels` and clamp the caller's effort to the nearest supported value (rounding toward the most capable when above the declared maximum, the least capable when below the minimum).
  - Empty list keeps the pass-through default for OpenRouter-style providers that perform their own effort translation.
  - Shared `clamp_effort_to_supported` helper in a new `routectl-providers::effort` module.

### Fixed

- **`thinking` stripped when `tool_choice` forces tool use.** Anthropic Messages and Bedrock Converse reject `thinking` paired with `tool_choice = {type:"any"|"tool"}`.
  - Strip `thinking` (not `tool_choice`) so caller intent to force a named tool is preserved; `auto`, `none`, absent are unaffected.

- **Stale `extra_headers` doc references renamed to `header_extras`.** Field was renamed in v0.6.0; a few snippets and the example config still referenced the legacy spelling.

- **`cache_control` system-block drop demoted from WARN to DEBUG.** OpenAI Responses has no equivalent surface; the strip is correct, the WARN level just trained operators to ignore real WARNs.

- **CI clippy gate tightened to `--all-features`.** The clippy steps in `ci.yml` and the local pre-commit hook were labeled "all features" but omitted the flag, so feature-gated test files never type-checked under the strict gate; tightening exposed pre-existing breakages in `live_matrix.rs`.

- **Doc-vs-code currency sweep.**
  - `[providers.X]` / `[models.X]` field placements, `adaptive_thinking` -> `supports_adaptive_thinking` rename references, the `stream_first_byte_timeout_ms` resolution table (now three tiers: model > provider > global), DeepSeek `context_management` example base URL with `/anthropic` suffix, the `header_extras["anthropic-beta"]` mechanism, the corrected `effort_levels` clamping description, the `anthropic.rs` -> `anthropic/{mod,parse,render,stream}` directory split, the corrected `MAX_LOG_BODY_EXCERPT` size in `LOGGING.md`.
  - Cross-doc links converted from bare backtick text to Markdown link syntax.

### Removed (BREAKING)

- **`thinking` and `effort` on `[models.X]`** -- replaced by three declarative capability fields:
  - `supports_adaptive_thinking` (bool, selects the adaptive vs legacy thinking wire shape), `effort_levels` (array, default `["low","medium","high"]`; drives clamping; empty = pass-through), `max_thinking_budget` (u32 tokens, default 0 = no cap).
  - Migration: declare capabilities explicitly on each `[models.X]` block per the vendor docs.
  - The `EffortLevel` enum and the `merge_reasoning_defaults_into` helper are deleted.

- **`adaptive_thinking` on `[providers.X]` of kind `anthropic-api`** -- the egress now reads `supports_adaptive_thinking` from `RoutectlInternal` per request.
  - `Bedrock-Invoke` and `Bedrock-Converse` keep the static `adaptive_thinking` field on `BedrockConfig` because Bedrock model IDs do not carry the same Anthropic-vs-Bedrock split.

- **`fallback_on_status` on `[retry]`** -- replaced by the two-field `retry_allowlist` / `retry_denylist` schema (mutually exclusive at config-load).
  - With both unset (the new default) every 4xx / 5xx falls back, which is strictly more permissive than the previous 15-code default and still covers Cloudflare extended 5xx codes (520-527, 530); operators wanting the narrow behavior set `retry_allowlist` explicitly.
  - No back-compat shim: configs using `fallback_on_status` need a one-line rename.

### Security

- **OAuth callback rate limiting** (two-window guard).
  - Per-source-port (30 hits / 10s) AND listener-wide (60 hits / 10s) on the loopback callback, so a co-resident process spraying ephemeral ports cannot drown a legitimate browser callback during the 120s login window.
  - Memory bounded (256-entry LRU + capped VecDeque). State-valid browser callbacks bypass the tracker entirely.

- **OAuth refresh hygiene.**
  - The OAuth HTTP client disables redirect-following so a 307/308 from the IdP cannot replay the refresh-token POST to a different host.
  - Refresh-flow errors and JSON parse errors omit upstream body excerpts (some IdPs reflect request fields in error envelopes; refresh bodies carry the long-lived refresh token).

- **Anthropic upstream-error body excerpts sanitized in WARN logs.** The 4xx / 5xx WARN logs in `complete()` and `stream()` used to emit `body_excerpt = %msg` directly from the upstream message; an upstream returning CRLF in `error.message` could forge log lines on text-format tracing subscribers.

- **`capture_fixtures.sh --out` rejects symlink components.** A dangling symlink under `captured/` could let fixture writes (which carry raw upstream headers) land outside the gitignored tree.
  - A per-component `[ -L ]` walk now runs before physical resolution. `--allow-unsafe-out` still bypasses the check for legitimate symlink-traversal use cases.

## [0.6.0] - 2026-05-20

The big v0.6 release: layered provider + model config, dispatch
hygiene fixes, openai-compat normalization, and a wave of dogfood
fixes from daily live use.

### Added

- **Layered provider + model config**.
  - `[providers.X]` carries transport-wide knobs (auth, base URL, runtime gates) and `[models.X]` carries per-model behavior (reasoning, dialect, quirks).
  - Two fields live on BOTH layers and merge at dispatch time -- `header_extras` and `payload_extras` -- with model winning on key collision and `anthropic-beta` comma-unioning across all sources.
  - The router's `apply_layered_overlays` helper runs the merge before calling `provider.complete()` / `provider.stream()` so the `Provider` trait surface stays stable across all four concrete providers (openai-compat, anthropic-api, bedrock, openai-responses).

- **`[models.X]` first-class TOML table**.
  - Required: `provider` (key in `[providers.X]`), `upstream` (wire model id).
  - Optional: `thinking` (bool or `"adaptive"`), `effort` (enum), `reasoning_dialect`, `history_reasoning`, `additional_request_fields`, `anthropic_beta`, `stream_first_byte_timeout_ms`, `header_extras`, `payload_extras`, `selectable`.

- **Suffix-glob alias keys** in the unified `[aliases]` table:
  - `"claude-opus-*" = "heavy"` matches any wire model starting with `claude-opus-`.
  - Lookup precedence: exact match > longest matching prefix > `default`.
  - Alias values are `String | Vec<String>` -- single string is a one-entry chain, list is a fallback chain.

- **`Router::new` precomputes** a `BTreeMap<String, Arc<ResolvedModel>>` from `[models]`, so dispatch is one O(1) lookup per hop. Unknown nicknames in alias chains fail at startup, not at first request.

- **Tracing dispatch events** carry `model = <nickname>` alongside `provider = <provider_name>` for per-model triage.

- **`anthropic-beta` HTTP header lifted into canonical `req.anthropic_beta`**.
  - The Anthropic TypeScript SDK translates the `betas: [...]` SDK option into an `anthropic-beta: a,b,c` HTTP header (not a body field); claude-code uses this surface for first-party betas (context-management, prompt-cache-1h, adaptive-thinking, ...).
  - routectl now lifts the header so the egress emits it in the upstream body (Anthropic accepts either surface).

- **`POST /v1/messages` openai-responses provider** (default-on `openai-responses` Cargo feature).
  - ChatGPT Codex endpoint via `chatgpt-oauth` bearer JWT.
  - Stream-only (`complete()` forces `stream:true` and drains SSE to `response.completed`).
  - Flat Responses-shape tools and `tool_choice`.
  - `instructions` field always serialized (the server 400s if absent).

- **Operator-owned Bedrock allowlists** -- `[bedrock] allowed_betas` and `[bedrock] allowed_body_fields` in TOML.
  - Filters the body's `anthropic_beta` array (Invoke and Converse) and any forward-compat body fields the Anthropic ingress sweeps in (`mcp_servers`, `diagnostics`, `context_hint`, `speed`, ...).
  - routectl ships no built-in default; AWS schema drift is operator-tracked.
  - Empty list (or omitted `[bedrock]` section) is pass-through for discovery -- bring up routectl, observe sent flags via `ROUTECTL_LOG=routectl_providers::bedrock=trace`, populate the lists.
  - `examples/bedrock.toml` ships the empirical 2026-05-12 baseline (16 betas + 16 body fields).

- **`history_reasoning` per-provider knob** on `[providers.X]` of type `openai-compat`.
  - Three values: `auto` (default; defer to the dialect's strip-vs-preserve default), `strip` (required for DeepSeek v3 and vLLM <= 0.6), `preserve` (required for DeepSeek v4+ and vLLM 0.7+ hosts that 400 on missing echo-back).
  - Per-dialect preserve impls: DeepSeek and vLLM render `reasoning_content` scalars; OpenRouter renders typed `reasoning_details[]`; OpenAI and Passthrough are no-ops.

- **Per-provider and per-model timeout overrides**: `request_timeout_ms` and `stream_first_byte_timeout_ms`.
  - Resolution priority: per-model > per-provider > global `[retry]`.
  - Eliminates alias-level repetition (e.g. NIM cold-start, Opus 4.7 high-effort).

- **CF extended 5xx range in default `fallback_on_status`**: `[408, 429, 500, 502, 503, 504, 520-527, 530]`.
  - Cloudflare-fronted upstreams (opencode.ai, openrouter.ai) surface upstream-origin failures via 520-527; without these in the default list, a single 520 would kill a request even when a sibling provider in the chain could have served it.

- **`ROUTECTL_TRACE_BODY_BYTES` env var** to override the 16 KB TRACE body cap at process start.
  - Set to 1 MB (`1048576`) for live-traffic fixture capture; real claude-code requests routinely exceed 16 KB.
  - Resolved cap is announced once at server boot.

- **`scripts/capture_fixtures.sh`** -- operator script that drains the TRACE log into per-request fixture directories under `crates/routectl-cli/tests/fixtures/captured/` (gitignored). Atomic writes via `.tmp.<id>.XXXXXX` rename pattern.

- **`docs/PROVIDER-QUIRKS.md`** -- operator-facing config guide.
  - Per-model rows for Anthropic Opus 4.7+ (adaptive thinking), DeepSeek v4 (echo-back), vLLM 0.7+, NIM (reasoning_effort gate + cold-start cushion), Anthropic / Bedrock / OpenRouter / OpenAI.
  - Cross-cutting timing notes, multi-host fallback chain examples, troubleshooting matrix.

- **`SECURITY.md`** -- vulnerability disclosure policy.

### Fixed

- **Per-model circuit breaker isolation**.
  - Two `[models.X]` rows pointing at the same `[providers.X]` now have independent breaker counters and RPM buckets.
  - State is keyed by `[models.X]` nickname, not by provider name -- a single flaky model no longer trips the breaker for every healthy sibling on the same transport.

- **Bedrock SSO probe deduplication** across models on one `[providers.X]`. The factory now caches resolved AWS credentials per provider name; building 5 Bedrock models on one provider hits the credential chain once instead of 5x.

- **Alias chain validation at startup**. `serve` and `routectl test` reject `[aliases]` chains pointing at unknown OR `selectable = false` `[models.X]` nicknames before the server binds, instead of silently returning `UnknownAlias` at first request time. Validator accumulates every offending alias/nickname pair into one consolidated error.

- **Per-model `header_extras` reaches the wire**. The merged value (provider + model + ingress) lands on `req.anthropic_beta` and the Anthropic egress emits one comma-unioned `anthropic-beta` HTTP header.

- **Anthropic legacy thinking budget clamp**.
  - Drop legacy `thinking: Enabled` when `req.max_tokens <= 1024` (Anthropic requires `max > budget`, floor `budget >= 1024`); enforce both the 1024 floor and the `max - 1` ceiling on every Enabled emission path.
  - Caught live on probe-sized requests (e.g. title-generation, topic-summary, "continue?" prompts with `max_tokens=64`) when the operator's per-model config carried `thinking = true effort = high`.
  - Bedrock Invoke + Converse share the helper transitively.

- **openai-compat: strip vendor envelope + lift usage sub-bags**.
  - Anthropic-shape ingress + openai-compat upstream was bleeding envelope fields (`object`, `system_fingerprint`, `cost`) and four DeepSeek/OpenAI usage sub-bags (`prompt_cache_hit_tokens`, `prompt_cache_miss_tokens`, `prompt_tokens_details`, `completion_tokens_details`) back to the Anthropic-shape response.
  - Now lifted to canonical `Usage.reasoning_tokens` and `Usage.cache_read_input_tokens` and stripped from the extras catchall.
  - Mirrored on the SSE path before serde (`UsageDelta` has no extras flatten).

- **`tool_choice` shape mismatch: OpenAI bare-string -> Anthropic tagged-enum**.
  - Anthropic's Messages API and Bedrock-Invoke reject `tool_choice: "auto"` with a 400.
  - The Anthropic-API egress now translates `"auto" | "none" | "required"` and the OpenAI `{"type":"function","function":{"name":"X"}}` object map to Anthropic-shape `{"type":...}`.
  - Anthropic-shape inputs pass through unchanged.

- **Top-level `system` leaks onto openai-compat wire**.
  - The OpenAI ingress lifts wire `role: "system"` into canonical `req.system` (Anthropic-shape top-level field).
  - The openai-compat egress now performs the inverse lower: prepends a synthetic `role: "system"` message and strips the top-level `system` key.
  - Strict hosts (NVIDIA NIM) used to 400 with `Validation: Unsupported parameter(s): system`.

- **OpenAI ingress: `reasoning_content` keys coalesced before schema deserialization**.
  - DeepSeek-shape `reasoning_content` was arriving unmerged on `messages[].reasoning_content`, missing the canonical `reasoning` lift on multi-turn echo-back.
  - Added pre-deserialization coalescer mirroring the response-side `merge_reasoning_keys`.

- **`prompt_tokens` translation: cache_creation/cache_read summed into Anthropic streaming usage**. The Anthropic SSE response now captures `message_start` input usage, sums `input_tokens + cache_creation_input_tokens + cache_read_input_tokens` into the closing `message_delta` `UsageDelta`, and exposes per-TTL cache breakdown via field-level merge.

- **Stop-sequence end-to-end**.
  - Preserve the matched stop sequence through canonical so the Anthropic ingress can emit `stop_reason: "stop_sequence"` + `stop_sequence: "<value>"` instead of collapsing to `end_turn`.
  - Previously broke claude-code structured-output flows (stop_sequence fences the output) by flagging `is_error: true` on the result envelope.
  - Bedrock Converse is a known follow-up -- AWS surfaces the matched sequence via `additionalModelResponseFields` only when the request opts in.

- **Router log clarity: chain-exhausted vs fallback hop**. Both `complete()` and `stream()` previously WARNed "fallback to next" on every fallbackable terminal error including the LAST chain entry. Now emits "chain exhausted; no fallback target available; request will fail" when no next target exists.

- **WARN at egress when canonical reasoning is silently stripped**. Operator visibility for the `history_reasoning = "auto"` + strip dialect case where the request actually carried reasoning.

- **Alias glob double-parse**. `Router::new` parsed each `*`-bearing alias key twice; pattern is now reused via let-binding.

- **`routectl test` help text and module docstring** referenced the removed `provider:model` direct-target form. Now references the alias key / model nickname inputs the v0.6.0 router accepts.

### Security

- **Log redaction at TRACE level**.
  - `ROUTECTL_LOG_REDACT_PROMPTS=1` walks every traced body and replaces known prompt-bearing fields (text blocks, system, instructions, tool_use input, function_call arguments, refusal blocks, image source data, image_url data URIs, Bedrock Converse `toolUse.input`) with `<redacted len=N>` placeholders while preserving structural fields (model, tools, sampling params, finish_reason, usage).
  - Read once on first traced body; one-shot startup log line reports the resolved value.

- **gitleaks workflow + `.gitleaks.toml`** -- secret scan on every PR + push + weekly full-history sweep. Inherits the default rule set; allowlists Cargo.lock, target/, and the captured/ fixture directory.

- **CI hygiene**: pinned every third-party action to a commit SHA with a version comment (floating tags can be retroactively moved by an attacker), added `permissions: contents: read` at the workflow level.

### Removed (BREAKING)

- **`enabled` on `[models.X]`** -- renamed to `selectable` to free the TOML key for the flattened `ReasoningDefaults::enabled` (reasoning on/off). Operators wanting per-model reasoning-off semantics now write `enabled = false`; `selectable = false` is the routing-disable knob.
- **`[aliases.X.retry]` per-alias retry overrides** -- removed when `[aliases]` collapsed into a flat wire-string -> nickname-or-chain map. Use the global `[retry]` table; per-error-class caps (`retry_on_429`, `retry_on_5xx`, `retry_on_network`) cover the knobs operators previously set per alias.
- **`type` field on `[providers.X]`** -- renamed to `kind` to disambiguate from the `type` Rust keyword.
- **`model_id` on `[providers.bedrock-X]`** -- moves to `[models.X].upstream`. Bedrock providers are no longer 1:1 with a model.
- **`thinking`, `enabled`, `adaptive_thinking` on `[providers.X]`** -- move to `[models.X]`. Per-provider was the wrong granularity; two models on one provider can now carry different reasoning floors.
- **`additional_model_request_fields` on `[providers.bedrock-X]`** -- renamed to `additional_request_fields` and moved to `[models.X]`.
- **`default_extras` on `[providers.X]`** -- moves to `[models.X]`.
- **`[ingress.X.aliases]` per-ingress alias maps** -- collapsed into the unified top-level `[aliases]` table.
- **`[aliases.X] chain = [...]` sub-tables** -- chains live as list values directly in `[aliases]`: `heavy = ["opus", "sonnet"]`.
- **top-level `default_model = "..."`** -- replaced by `default = "..."` inside `[aliases]`.
- **`[bedrock] anthropic_beta`** -- renamed to `[bedrock] allowed_betas`.

### Deferred

- **Per-model `default_extras` and `chat_template_kwargs`** deferred until the egress wiring lands; they will return as `[models.X]` fields in a future release. The provider-side fields (`OpenAiCompatConfig::default_extras`, `chat_template_kwargs` on the wire) are unaffected -- callers continue to send them per-request via `provider_extras`.
- **Bedrock Converse stop_sequence round-trip** -- AWS surfaces the matched sequence only when the request opts into `additionalModelResponseFieldPaths`. Tracked as a follow-up.
- **OAuth token hot-rotation.** routectl reads `ROUTECTL_ANTHROPIC` once at startup; a credentials.json rotation by claude-code requires a routectl restart. Manual snapshot + restart workflow today; inotify-based file-watch is staged for a future release.

### Migration

No automated migration tool; old configs hit raw serde errors at
startup. Hand-edit your TOML against the new shape -- see
`examples/config.toml` for a complete reference.

## [0.4.0] - 2026-05-10

### Added

- **Native AWS Bedrock provider** (`type = "bedrock"`). Speaks SigV4 directly to `bedrock-runtime.<region>.amazonaws.com`, with both `InvokeModel` (per-vendor body shape, default) and `Converse` (vendor-neutral envelope) request paths selectable via `api_shape = "invoke" | "converse"`.
  - Streaming responses are decoded from the AWS eventstream binary frame format and re-emitted as routectl `ChatChunk`s; in-stream Anthropic `error` events (`overloaded_error`, `rate_limit_error`, etc.) surface as `Error::Upstream` with mapped HTTP status codes rather than silently truncating.
  - Credentials resolve via four mutually exclusive `creds.kind` shapes:
    - `bearer-key` -- short-term Bedrock API key from the AWS console. Skips SigV4 entirely and sends `Authorization: Bearer <key>`.
    - `static` -- raw `access_key_ref` / `secret_key_ref` / optional `session_token_ref`, each via routectl `SecretRef` URIs.
    - `profile` -- a named profile in `~/.aws/credentials`, with SSO auto-refresh via `aws-config`.
    - `default-chain` -- standard AWS provider chain (env -> profile -> SSO -> web identity / IRSA -> EC2/ECS metadata).
  - Gated behind a `bedrock` Cargo feature (default on for the binary; library consumers can opt out with `--no-default-features` to skip the `aws-config` / `aws-sigv4` / `aws-smithy-eventstream` dep tree).
  - Per-provider `user_agent` override is supported and recommended for IAM policies that gate access via the `aws:UserAgent` condition key.
  - Per-provider `anthropic_beta` flags route into the request body's top-level `anthropic_beta` array (Invoke) or `additionalModelRequestFields.anthropic_beta` (Converse). `additional_model_request_fields` is a free-form merge point for vendor-specific knobs.
  - Note: For Anthropic models, both `Invoke` and `Converse` adapters are wired and live-tested. Converse for non-Anthropic Bedrock vendors (Mistral, Llama, Cohere) is staged for a later cut.

- **`POST /v1/messages` Anthropic ingress**, full tool-call round-trip, thinking blocks + signature preservation, typed SSE events (`message_start` / `content_block_*` / `message_delta` / `message_stop`), server-side model-id -> alias mapping (`[ingress.anthropic.aliases]`), and `x-routectl-alias` header override.
  - Two ingress dialects (OpenAI + Anthropic) feeding one canonical request shape; any client speaking either wire format routes through any backend.

- **Canonical internal shape** absorbs Anthropic features losslessly:
  - typed `ContentPart` (Text / Image / ImageUrl / Document / ToolUse / ToolResult / Thinking / RedactedThinking / Other), typed `SystemContent` (Text or Blocks), typed `ToolDef` (Custom / Other), top-level `cache_control` and `anthropic_beta`, and `Usage` cache stats.
  - Forward-compat catchalls (`ContentPart::Other`, `ToolDef::Other`, `ContentBlock::Other`) pass unknown Anthropic block types through verbatim on the all-Anthropic path.
  - `cache_control::validate` enforces the 4-breakpoint cap and 1h-before-5m TTL ordering at ingress.

- **Listener-side auth** via static config tokens (`[server.auth] tokens = [...]`) accepts both `x-api-key` and `Authorization: Bearer`. Inbound auth is fully decoupled from upstream credentials (no bridging, no token storage).

- **`strict_translation`** server flag.
  - Default `false` emits `tracing::warn!` on lossy seams (cache_control dropped on openai-compat egress, ContentPart::Other forward-compat blocks on egresses that don't carry them, Anthropic builtin tools dropped).
  - `[server] strict_translation = true` upgrades all of these to a 400 Bad Request, rejecting the request before it hits upstream.

- **Adaptive thinking** for Anthropic Opus 4.7+. Per-provider `adaptive_thinking = true` on `[providers.X]` of type `anthropic-api` or `bedrock` rewrites the request to the new `thinking: {type: "adaptive"}` + `output_config: {effort: "..."}` shape; budget is no longer caller-provided.

- **`extra_headers` and `user_agent` on `AnthropicApiConfig`** and `[providers.X]` of type `anthropic-api`. Mirrors the existing fields on `OpenAiCompatConfig`.
  - Use `extra_headers` to declare any `anthropic-beta` flags (e.g. `context-1m-2025-08-07`, `prompt-caching-2024-07-31`).
  - Use `user_agent` to override the outbound UA, useful for IAM-gated upstreams whose policy condition matches on `aws:UserAgent`.

- **Universal 4xx/5xx self-diagnosing logging**.
  - Outgoing request body at `tracing::trace!`, ingress body at `tracing::trace!`, full upstream error body at `tracing::debug!` (cap 4 KB) on every 4xx/5xx from any provider.
  - Request-id correlation across the chain so `grep request_id=<id>` shows ingress -> egress -> upstream response in one shot.

### Security

- **`extra_headers` cannot override auth-bearing headers**. TOML-supplied `extra_headers` entries that case-insensitively match `authorization`, `x-api-key`, or `host` are now ignored with a `tracing::warn!` instead of silently overwriting the provider's auth header. This applies to both `anthropic-api` and `bedrock` providers.
- **`BedrockCreds` redacts secret material in `Debug` output**. `secret_access_key`, `session_token`, and bearer keys never appear in `tracing` events, panic messages, or test failures. `access_key_id` is shown as a 4-character prefix so operators can identify the active key. `BedrockConfig` is safe by transitivity.
- **Eventstream parser caps single-frame size at 8 MB**. Defends against a malicious or compromised upstream advertising a giant `total_length` to drive the inbound buffer toward OOM. Real Bedrock chunks are KB-scale.

### Changed

- **BREAKING (config-level)**: `auth_kind = "oauth-bearer"` no longer auto-injects `anthropic-beta: oauth-2025-04-20`.
  - Beta flags are now declared explicitly in `extra_headers`, decoupling auth method from capability gates.
  - This unblocks API-key-auth users from setting `context-1m-*`, `prompt-caching-*`, and `extended-thinking-*` gates via the same channel.

  Migration -- if you used `auth_kind = "oauth-bearer"`, add to your
  TOML:
  ```toml
  [providers.<your-anthropic-provider>.extra_headers]
  "anthropic-beta" = "oauth-2025-04-20"
  ```
  Or, if you want the OAuth gate alongside other beta flags, comma-join:
  ```toml
  "anthropic-beta" = "oauth-2025-04-20,context-1m-2025-08-07"
  ```

### Fixed

- **Bedrock eventstream prelude drain on `Incomplete`**. Multi-chunk HTTP body responses (any long Opus stream) hit `InvalidUtf8String` mid-stream because the decoder consumed the 12-byte prelude into state but the caller didn't drain the cursor on `Incomplete`, so the next iteration reread the prelude bytes as headers. Fixed by draining `cursor.position()` from the buffer before breaking.

## [0.2.0] - 2026-05-06

### Added

- **Tier-1 retry/timeout policy**: per-error-class retry caps (`retry_on_429`, `retry_on_5xx`, `retry_on_network`), `request_timeout_ms` per attempt, `stream_first_byte_timeout_ms`, jitter on backoff.
- **Tier-2 routing gates**: per-provider `rpm_limit` (token-bucket), passive circuit breaker (`circuit_failures` + `circuit_cooldown_ms`), per-request `x-routectl-disable-fallbacks` header.
- **Anthropic OAuth bearer auth**: `auth_kind = "oauth-bearer"` on `[providers.X]` of type `anthropic-api`. Sends `Authorization: Bearer ...` plus `anthropic-beta: oauth-2025-04-20` against the same `/v1/messages` endpoint, for callers that prefer that wire format over an `x-api-key` header.
- **Opinionated alias groups** in `examples/config.toml`: `heavy`, `med`, `cheap`, `local`, `reasoning`.
- **`ModelProfile` registry** for per-model quirks (`drops_sampling_params`, `requires_reasoning_effort`, `supports_adaptive_thinking`, `uses_chat_template_kwargs`).
- **`Dialect` trait** and `openai_compat/dialects/` per-dialect modules routing request/response/SSE through static dispatch.
- **`file://` SecretRef variant**: TOCTOU-safe (open-once + fd-based `fstat`), refuses non-regular files, refuses world/group-readable files, requires absolute paths.

### Changed

- **Public config types are `#[non_exhaustive]`**: `ProviderEntry` (enum + every variant), `ProviderRuntimePolicy`, `AliasEntry`, `RetryPolicy`, `RouterOptions`.
  - External callers construct via the per-variant `ProviderEntry::*` factories and the chainable `with_runtime` / `with_extra_headers` / `with_default_extras` / `with_reasoning_dialect` / `with_base_url` / `with_anthropic_version` / `with_organization_id` / `with_auth_kind` setters.
  - Variant-specific setters panic on wrong-variant misuse rather than silently dropping values.
- **Stream cancellation** now distinguishes half-open probe drop (records failure, releases the in-flight slot, re-trips circuit) from steady-state drop (records success, healthy provider doesn't flap on client cancel).
- **Half-open circuit breaker is single-probe under concurrent load**. An explicit `half_open_in_flight` flag gates concurrent requests so exactly one probe runs at a time after cooldown.
- **Per-attempt gate accounting**: RPM and breaker now debit on every upstream call (was per-request), so retries can't bypass the per-provider rate limit.
- **`ProviderEntry::redact_secrets()` and `secret_uris()`** are exhaustive methods on the type. The CLI delegates rather than matching on the variants itself, so any future variant fails to compile until redaction is wired up (closes the silent-secret-leak footgun).

### Removed

- **OS keychain support** is gone. `SecretRef` is now `env://`, `file://`, or `literal:` only. Rationale: routectl is not a credential-discovery tool and we don't want the keychain-permission prompt giving the wrong impression.

### Fixed

- **`file://` TOCTOU window closed**. `file://` reads no longer have a TOCTOU window between permission check and read; the open file descriptor is `fstat`-ed and read from in one go.
- **`file://` rejects non-absolute paths**. `file://` URIs reject non-absolute paths instead of resolving them cwd-dependently.
- **Stream-mid-failure charges the circuit breaker**. Previously a provider that consistently emitted one byte and died would never be quarantined.
- **Drop-time mutex poisoning recovered in the stream breaker**. Recovered via `into_inner()` instead of panicking, so cancellation cleanup stays non-aborting.

## [0.1.0] - 2026-05-06

Initial release.

- **Single binary**, OpenAI-compatible HTTP server bound to `127.0.0.1` by default.
- **Two provider classes**: `openai-compat` (6 reasoning dialects: `openai`, `deepseek`, `vllm`, `raw-think-tag`, `openrouter`, `passthrough`) and `anthropic-api` (api-key auth; `thinking` blocks with `signature` preserved across multi-turn tool use).
- **Reasoning normalization** to OpenRouter-shape `reasoning_details[]` with provider-tagged `format`.
- **Streaming SSE both directions**, including stateful `<think>` tag handling for tags split across chunk boundaries.
- **Fallback chain** on 408/429/5xx/timeout (no fallback once first chunk has streamed).
- **Per-provider retry** with exponential backoff.
- **TOML config** in `~/.config/routectl/config.toml`.

[Unreleased]: https://github.com/meepolabs/routectl/compare/v0.9.0...HEAD
[0.9.0]: https://github.com/meepolabs/routectl/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/meepolabs/routectl/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/meepolabs/routectl/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/meepolabs/routectl/compare/v0.4.0...v0.6.0
[0.4.0]: https://github.com/meepolabs/routectl/compare/v0.2.0...v0.4.0
[0.2.0]: https://github.com/meepolabs/routectl/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/meepolabs/routectl/releases/tag/v0.1.0
