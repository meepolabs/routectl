  // ---- transport -------------------------------------------------------

  // The browser tests drive the late-answer cases of the response-currency
  // guard below (page_browser_epoch_tests.rs); a real slow ledger is verified
  // BY HAND -- see dashboard-manual-checklist.md beside this source, and run
  // it before shipping a change here.

  // Issue one request under an abort budget and classify the outcome. The
  // ONLY place a fetch happens; both the GET poll and the QUERY aggregate
  // share this classifier so their failure vocabularies cannot drift.
  //
  // Outcomes: ok(json) | overloaded (503) | forbidden (403) |
  // rejected (400/405 -- a deterministic refusal of THIS request shape) |
  // timeout (abort) | network (refused / other error / other non-2xx).
  function safeRequest(url, init, ctrl, budgetMs) {
    var timeout = setTimeout(function () { ctrl.abort(); }, budgetMs);
    var opts = { signal: ctrl.signal, cache: 'no-store' };
    Object.keys(init || {}).forEach(function (k) { opts[k] = init[k]; });
    return fetch(url, opts).then(function (resp) {
      if (resp.status === 403) { return { kind: 'forbidden' }; }
      if (resp.status === 503) { return { kind: 'overloaded' }; }
      if (resp.status === 400 || resp.status === 405) {
        return { kind: 'rejected', status: resp.status };
      }
      if (!resp.ok) { return { kind: 'network' }; }
      return resp.json().then(function (json) { return { kind: 'ok', json: json }; });
    }).catch(function (err) {
      return { kind: (err && err.name === 'AbortError') ? 'timeout' : 'network' };
    }).then(function (out) {
      clearTimeout(timeout);
      return out;
    });
  }

  // GET a status URL under the TIMEOUT_MS budget. No request body, no mutating verb
  // -- fetch defaults to GET and none is set.
  function fetchStatus(url, ctrl) {
    return safeRequest(url, null, ctrl, TIMEOUT_MS);
  }

  // ---- response currency -----------------------------------------------

  // Every independently fetched source has its own epoch: the number of the
  // newest request issued for it, bumped again when the page goes terminal.
  // A request takes a ticket (source, epoch, state key) when it is issued,
  // and its answer applies only while BOTH still hold: no newer request for
  // the source was issued since (the epoch), and the page still wants the
  // source for that same state (the key, see wantedFetchKey). Aborting a
  // superseded request is only an optimization: an answer already on its way,
  // or a fetch that never honours the signal, is stopped here.
  var AGGREGATE_FETCH = 'aggregate';
  var FETCH_SOURCES = [AGGREGATE_FETCH, PROBLEMS_SOURCE].concat(QUERY_SOURCES);
  var FETCH_EPOCHS = {};
  FETCH_SOURCES.forEach(function (name) { FETCH_EPOCHS[name] = 0; });

  function issueFetchTicket(source, key) {
    FETCH_EPOCHS[source] += 1;
    return { source: source, epoch: FETCH_EPOCHS[source], key: key };
  }

  function fetchTicketIsCurrent(ticket) {
    return ticket.epoch === FETCH_EPOCHS[ticket.source] &&
      ticket.key === wantedFetchKey(ticket.source);
  }

  // The state key the page wants `source` answered for right now. A QUERY
  // source is wanted only while the active view issues it, and then for the
  // body it would send; a GET source asks for one fixed URL, so its key is
  // its own name, and the problem list is wanted only while a view shows it.
  function wantedFetchKey(source) {
    if (source === PROBLEMS_SOURCE) { return wantsProblems() ? source : null; }
    if (QUERY_SOURCES.indexOf(source) < 0) { return source; }
    var body = queryBodyFor(activeTab);
    return (body && querySourceFor(activeTab) === source) ? queryBodyKey(body) : null;
  }

  // Terminal: no answer to any request issued so far may apply, and none of
  // them is worth waiting for.
  function invalidateEveryFetch() {
    FETCH_SOURCES.forEach(function (name) { FETCH_EPOCHS[name] += 1; });
    [aggregateCtrl, queryCtrl, problemsCtrl].forEach(function (ctrl) {
      if (ctrl) { ctrl.abort(); }
    });
    aggregateCtrl = null;
    holdQueryRead(null, null, false);
    problemsCtrl = null;
  }

  // ---- QUERY transport -------------------------------------------------

  // QUERY carries its OWN backoff state. A failing aggregate must never be
  // slowed by a failing QUERY and vice versa: the GET loop's healthy 5s
  // cadence is the page's liveness signal, so it stays 5s no matter how
  // badly the ledger aggregate is doing. Its waits, and the problem list's,
  // are measured on performance.now(): the system clock can be set back, and
  // a due time read from it would then be that much further away.
  var queryBackoffIndex = -1;      // -1 = follow the GET cadence; 0..n = index
  var queryTimer = null;
  var queryDueAtMs = 0;            // when the ladder's armed try falls due
  var queryCtrl = null;            // in-flight controller, for single-flight
  var queryCtrlSource = null;      // the query source queryCtrl was issued for
  var queryCtrlIsClick = false;    // queryCtrl is a read Refresh asked for
  // The body key a 400/405 refused, PER QUERY SOURCE. Overview and Usage
  // request different shapes against the same endpoint, so a refusal of one
  // shape says nothing about the other; keying by source keeps a rejected
  // Overview bucket from silencing Usage's retries (and vice versa) while
  // each shape's own key still stops repeating a refusal that will never
  // succeed -- a deterministic refusal repeated every 10s is noise, not
  // recovery -- until the input changes or the page reloads.
  var queryRejectedKeyBySource = {};
  // The body key of the last QUERY ATTEMPT and when it was issued. The 5s
  // aggregate nudge reads these so a selection that already fetched during
  // this interval is not fetched again the instant its round lands.
  var queryLastAttemptKey = null;
  var queryLastAttemptAtMs = 0;
  // The server reads for one QUERY at a time and answers `db_busy` at once
  // while it does, so another open page, or an aborted read that has not let
  // go yet, is enough to meet one. The same round is then asked again on
  // BUSY_RETRY_MS, and every BUSY_STEADY_RETRY_MS after that, outside the
  // backoff ladder. BUSY_LIMIT_MS after the first busy answer the database is
  // a problem to show: one read may take 10 s (the server's budget), so by
  // then more than one has held it. From there the source is `isBusySource`,
  // its reads follow the ladder, and Refresh asks at once (askBusyDatabase).
  // The count belongs to one selection: queryInputChanged and any other answer
  // end it.
  var BUSY_CODE = 'db_busy';
  var BUSY_RETRY_MS = [150, 300, 600];
  var BUSY_STEADY_RETRY_MS = 1000;
  var BUSY_LIMIT_MS = 15000;
  var queryBusySinceMs = null;     // first busy answer in a row, null = none
  var queryBusyRetries = 0;        // retries armed since then
  var queryBusyRetryArmed = false; // queryTimer holds the next one

  // The transport-level unavailable codes a 200 QUERY can carry. These are
  // the SAME failure families the HTTP-level arms cover (a busy or
  // unreadable ledger, a fired query deadline), so they engage the same
  // QUERY-only backoff even though they arrive over a 200.
  var QUERY_RETRY_CODES = { db_busy: true, db_unavailable: true, query_timeout: true };

  // The request body for a view, or null when the view is not query-backed.
  // The shape is looked up whole from QUERY_SHAPES for the live selection and
  // copied field-for-field -- nothing is overwritten afterwards, so every body
  // this page can emit is a declared shape the drift test has validated. Only
  // the optional provider and model scopes are added on top (the server
  // accepts both against any shape); each is set only from the selection,
  // which an address value reaches only through the codec's closed-set check.
  function queryBodyFor(tab) {
    var source = querySourceFor(tab);
    return bodyFromShape(shapeFor(source), isScopedSource(source));
  }

  function queryBodyForSource(source) {
    return bodyFromShape(shapeFor(source), isScopedSource(source));
  }

  function bodyFromShape(shape, scoped) {
    if (!shape) { return null; }
    var body = {};
    Object.keys(shape).forEach(function (k) { body[k] = shape[k]; });
    if (scoped && selectedProvider) { body.provider = selectedProvider; }
    if (scoped && selectedModel) { body.model = selectedModel; }
    return body;
  }

  // Whether a query source's body carries the selection's scope: every one
  // does but a QUERY_SOURCE_DEFS entry marked `scoped: false`.
  function isScopedSource(source) {
    for (var i = 0; i < QUERY_SOURCE_DEFS.length; i++) {
      if (QUERY_SOURCE_DEFS[i].name === source) { return QUERY_SOURCE_DEFS[i].scoped !== false; }
    }
    return true;
  }

  // The request shape a query source stands for under the live selection, as
  // its QUERY_SOURCE_DEFS entry resolves it; null for any other source.
  function shapeFor(source) {
    return shapeAt(source, { window: selectedWindow, groupBy: selectedGroupBy });
  }

  // The same, under the selection `sel` (`{ window, groupBy }`).
  function shapeAt(source, sel) {
    for (var i = 0; i < QUERY_SOURCE_DEFS.length; i++) {
      if (QUERY_SOURCE_DEFS[i].name === source) { return QUERY_SOURCE_DEFS[i].shape(sel); }
    }
    return null;
  }

  // The source record a view's QUERY response belongs to, or null when the
  // view is not query-backed: its registered query source (see
  // viewQuerySource). One record per SHAPE, not one per route: the shapes
  // answer with different payloads, so a single record would let whichever
  // view polled last define what another renders from.
  function querySourceFor(tab) {
    var view = viewFor(tab);
    return view ? viewQuerySource(view) : null;
  }

  function findShape(window, groupBy, wantBucket) {
    for (var i = 0; i < QUERY_SHAPES.length; i++) {
      var s = QUERY_SHAPES[i];
      if (s.window === window && s.group_by === groupBy && !!s.bucket === wantBucket) {
        return s;
      }
    }
    return null;
  }

  // A stable key for a body: the same logical selection always serializes
  // identically, so the rejected-shape guard and the single-flight check can
  // compare selections by string.
  function queryBodyKey(body) {
    return JSON.stringify([
      body.window, body.group_by, body.bucket || '', body.provider || '', body.model || ''
    ]);
  }

  // Issue one QUERY for `source`. Single-flight: an in-flight request (for
  // any query source) is aborted, and this one's ticket supersedes every
  // earlier request for `source`, so a late response from the OLD selection
  // can never repaint the new one (it is dropped at the ticket check below
  // rather than rendered). Never reuses a consumed Request; the body is
  // stringified per logical key.
  function queryStatus(source, body, isClick) {
    dropQueryRead();
    var ticket = issueFetchTicket(source, queryBodyKey(body));
    var ctrl = new AbortController();
    holdQueryRead(ctrl, source, isClick);
    var init = {
      method: 'QUERY',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    };
    return safeRequest('/status/query', init, ctrl, QUERY_TIMEOUT_MS).then(function (out) {
      if (queryCtrl === ctrl) { holdQueryRead(null, null, false); }
      // A newer request for this source was issued, or the operator has left
      // the selection (or the view) this response describes.
      if (!fetchTicketIsCurrent(ticket)) { return { stale: true }; }
      return out;
    });
  }

  // The one place the in-flight QUERY changes: Refresh is blocked while it is
  // a read a click asked for, so the button follows every way such a read can
  // end or be replaced.
  function holdQueryRead(ctrl, source, isClick) {
    queryCtrl = ctrl;
    queryCtrlSource = source;
    queryCtrlIsClick = isClick;
    syncRefreshBtn();
  }

  function dropQueryRead() {
    if (!queryCtrl) { return; }
    queryCtrl.abort();
    holdQueryRead(null, null, false);
  }

  // Run one QUERY round for the active tab and re-arm the QUERY-only
  // schedule from its outcome. Returns a promise that never rejects.
  //
  // Deliberately carries NO in-flight guard of its own: single-flight is
  // enforced inside queryStatus, which aborts the previous request and issues
  // a newer ticket. A guard here would make an input change unable to
  // supersede a hung request -- exactly the case the ticket check exists
  // for -- so callers that must NOT supersede (the 5s nudge) check
  // queryInFlight() instead.
  //
  // `clickedAtMs` is set for a round the operator asked for (askBusyDatabase):
  // when it fails, the page's own schedule goes on as it was.
  function queryRound(clickedAtMs) {
    var body = queryBodyFor(activeTab);
    var source = querySourceFor(activeTab);
    queryBusyRetryArmed = false;
    if (terminal || !body || !source) { return Promise.resolve(); }
    var key = queryBodyKey(body);
    if (queryRejectedKeyBySource[source] === key) {
      // Nothing will answer a refused selection, so nothing may wait on one.
      settlePending(source);
      return Promise.resolve();
    }
    queryLastAttemptKey = key;
    queryLastAttemptAtMs = performance.now();
    return queryStatus(source, body, !!clickedAtMs).then(function (out) {
      if (!out || out.stale) { return; }
      if (isBusyAnswer(out)) {
        if (retryBusy(source)) { return; }
      } else {
        endBusyCount();
      }
      scheduleNextQuery(applyQueryOutcome(source, out, key), clickedAtMs);
      noteLedgerProviders(source, body);
    }).catch(function () {
      // A render throw must not wedge the QUERY loop; treat it as a failed
      // round and keep the GET loop untouched.
      scheduleNextQuery(false, clickedAtMs);
    });
  }

  // The operator's Refresh while the active view says the database is busy:
  // ask now rather than at the ladder's next step. A read already out, or a
  // short retry about to send one, is left to answer. The ladder's own try is
  // disarmed meanwhile, so that it cannot abort this read.
  function askBusyDatabase() {
    var source = querySourceFor(activeTab);
    if (!source || !isBusySource(SOURCES[source]) || queryInFlight()) { return; }
    clearTimeout(queryTimer);
    queryRound(performance.now());
  }

  // An armed busy retry counts as in flight: it is the same selection's
  // round, still waiting for the database.
  function queryInFlight() {
    return queryCtrl !== null || queryBusyRetryArmed;
  }

  // Whether `source`'s own request is out: issued and not yet answered, or
  // waiting on a busy retry for the active view's round.
  function queryInFlightFor(source) {
    if (queryCtrl !== null) { return queryCtrlSource === source; }
    return queryBusyRetryArmed && querySourceFor(activeTab) === source;
  }

  function isBusyAnswer(out) {
    return out.kind === 'ok' && !!out.json && out.json.unavailable === BUSY_CODE;
  }

  function endBusyCount() {
    queryBusySinceMs = null;
    queryBusyRetries = 0;
    queryBusyRetryArmed = false;
  }

  // Ask again after a busy answer. The BUSY_RETRY_MS steps change nothing on
  // screen; past them the figures `source` holds are marked stale, and a
  // source with none keeps its loading form. Returns false, leaving the
  // answer to be shown and backed off, once the limit has passed; the short
  // steps are always taken first, however slowly their answers came.
  function retryBusy(source) {
    var now = performance.now();
    if (queryBusySinceMs === null) { queryBusySinceMs = now; }
    var isShortStep = queryBusyRetries < BUSY_RETRY_MS.length;
    if (!isShortStep) {
      if (now - queryBusySinceMs >= BUSY_LIMIT_MS) { return false; }
      var rec = SOURCES[source];
      if (rec.data !== null && rec.state !== 'stale') { markSourceTransport(source); }
    }
    clearTimeout(queryTimer);
    queryTimer = setTimeout(queryRound,
      isShortStep ? BUSY_RETRY_MS[queryBusyRetries] : BUSY_STEADY_RETRY_MS);
    queryBusyRetries += 1;
    queryBusyRetryArmed = true;
    return true;
  }

  // Whether the 5s aggregate round should nudge the QUERY at all. The nudge is
  // a TOP-UP for a selection nobody has refreshed this interval -- a selection
  // change already issues its own immediate round, so nudging right after one
  // lands would double-fetch the same body. Both arms are needed: the
  // in-flight check covers a round still running, this one covers a round that
  // has just finished.
  function queryNudgeDue() {
    var body = queryBodyFor(activeTab);
    if (!body) { return false; }
    if (queryLastAttemptKey !== queryBodyKey(body)) { return true; }
    return (performance.now() - queryLastAttemptAtMs) >= BASE_MS;
  }

  // Map a QUERY outcome onto the query source record the round was issued for.
  // Returns whether the round counts as healthy for backoff purposes.
  function applyQueryOutcome(source, out, key) {
    if (out.kind === 'forbidden') { enterTerminal(); return false; }
    if (out.kind === 'rejected') {
      // A deterministic refusal of THIS body: stop retrying it, and say so
      // rather than showing a transport failure the operator cannot fix by
      // waiting. Recorded against `source`, not page-wide, so the OTHER
      // query shape keeps retrying on its own schedule.
      queryRejectedKeyBySource[source] = key;
      setSource(source, {
        state: 'incompatible',
        code: 'query_rejected',
        data: null,
        badge: null
      });
      renderSourceChanged(source);
      return true;
    }
    if (out.kind !== 'ok') {
      markSourceTransport(source);
      return false;
    }
    renderPanelGuarded(source, out.json);
    var rec = SOURCES[source];
    // A retryable data-source failure that arrived over a 200. A malformed
    // payload is NOT one: the source answered, so it earns no backoff.
    return !(isBusySource(rec) || (rec.state === 'unavailable' && QUERY_RETRY_CODES[rec.code]));
  }

  function scheduleNextQuery(ok, clickedAtMs) {
    clearTimeout(queryTimer);
    if (terminal || !queryBodyFor(activeTab)) { return; }
    if (!ok && clickedAtMs) { resumeQueryLadder(clickedAtMs); return; }
    queryBackoffIndex = ok ? -1 : Math.min(queryBackoffIndex + 1, BACKOFF_STEPS_MS.length - 1);
    // A healthy QUERY rides the GET cadence -- runRound nudges it once per
    // 5s round -- so it arms NO timer of its own here; a second timer would
    // double-fire it against that nudge. A failing one owns its own clock
    // and backs off on it, without ever touching the GET schedule.
    if (queryBackoffIndex < 0) { return; }
    armQueryLadder(performance.now() + BACKOFF_STEPS_MS[queryBackoffIndex]);
  }

  function armQueryLadder(dueAtMs) {
    queryDueAtMs = dueAtMs;
    queryTimer = setTimeout(queryRound, Math.max(0, dueAtMs - performance.now()));
  }

  // A read the operator asked for failed. The ladder keeps its step and its
  // due time; a try that fell due while that read was out comes one step
  // after the click.
  function resumeQueryLadder(clickedAtMs) {
    var isStillDue = queryDueAtMs > performance.now();
    armQueryLadder(isStillDue ? queryDueAtMs : clickedAtMs + BACKOFF_STEPS_MS[queryBackoffIndex]);
  }

  // The aggregate failed on transport. A healthy QUERY is only re-requested
  // by the aggregate round's nudge, so while the daemon is down nothing else
  // would ever mark it: a query source the outage touches takes the same
  // transport state as the GET sources. That is one holding a rendered
  // payload, or the one the active view issues (any request in flight is
  // that view's; an answer for another is dropped). A source no view has
  // asked for yet is left loading: nothing of it failed, and only its own
  // view's round would clear a mark. A source no request will answer (no
  // body for the selection, or a body the daemon refused) is left as it is,
  // since no recovery would clear the mark. A source whose own request is
  // still out is left to that request: its answer, or its own failure, is
  // the verdict on it. A source whose own reads found the database busy keeps
  // that reason: this failure says nothing about it, and it is not current
  // already. The first good round's nudge refetches.
  function markQuerySourcesTransport() {
    var issued = querySourceFor(activeTab);
    QUERY_SOURCES.forEach(function (name) {
      var body = queryBodyForSource(name);
      if (!body || queryRejectedKeyBySource[name] === queryBodyKey(body)) { return; }
      if (queryInFlightFor(name) || isBusySource(SOURCES[name])) { return; }
      if (name !== issued && SOURCES[name].data === null) { return; }
      markSourceTransport(name);
    });
  }

  // The request key each query source would be fetched for under the current
  // selection, whichever view is active.
  function queryKeysBySource() {
    var keys = {};
    QUERY_SOURCES.forEach(function (name) {
      var body = queryBodyForSource(name);
      keys[name] = body ? queryBodyKey(body) : null;
    });
    return keys;
  }

  // A selection change, made on any view: every query source whose request
  // key moved since `prior` drops the payload it holds for the old key and is
  // marked pending, whether or not the active view issues it. A view opened
  // later then shows its loading state, never the old selection's figures
  // under the new labels, and its own round settles the mark. A source whose
  // key did not move keeps its payload and is not marked.
  function resetMovedQuerySources(prior) {
    var now = queryKeysBySource();
    var moved = QUERY_SOURCES.filter(function (name) { return prior[name] !== now[name]; });
    markPending(moved);
    moved.forEach(function (name) {
      setSource(name, { state: 'loading', code: null, data: null, liveAt: null });
    });
  }

  // Every input that changes what the QUERY asks for funnels through here:
  // it aborts the in-flight request, also when the new selection sends none
  // (a view without a QUERY, or a shape the daemon refused), clears any
  // stale deterministic-refusal marker, and refreshes immediately. It leaves
  // the query source records alone: resetMovedQuerySources has already
  // dropped the payload of every source whose request key moved, and a
  // source whose key did not move still holds the answer for this same
  // request, so a failed refresh of it reads as stale, not as a first failure.
  function queryInputChanged() {
    endBusyCount();
    QUERY_SOURCES.forEach(endBusyReason);
    dropQueryRead();
    clearTimeout(queryTimer);
    // With no view issuing a QUERY, wantedFetchKey drops whatever the aborted
    // request still returns.
    if (!queryBodyFor(activeTab)) { return; }
    // Each source's refusal marker is checked against ITS OWN shape, not the
    // active tab's: the shapes can go stale on different tab switches,
    // and clearing only the active one would leave the inactive source
    // suppressed under a key its own next round will never produce again.
    // Iterates ALL views (not just the current query-backed ones) so a
    // future query-backed view is covered automatically -- queryBodyFor
    // returns null for a non-query view, which the guard below filters out.
    VIEWS.forEach(function (view) {
      var tabBody = queryBodyFor(view.id);
      var tabSource = querySourceFor(view.id);
      if (!tabBody || !tabSource) { return; }
      if (queryRejectedKeyBySource[tabSource] !== queryBodyKey(tabBody)) {
        delete queryRejectedKeyBySource[tabSource];
      }
    });
    queryBackoffIndex = -1;
    queryRound();
  }

  // ---- poll loop -------------------------------------------------------

  function tick() {
    if (terminal || running) { return; }
    running = true;
    syncRefreshBtn();
    runRound().then(function (res) {
      running = false;
      if (res && res.terminal) { updateFavicon(); return; }
      scheduleNext(!!(res && res.ok));
      updateFavicon();
      problemsRound();
    }).catch(function () {
      // A bug in rendering must not wedge the loop; treat as a failed
      // round and keep polling with backoff.
      running = false;
      scheduleNext(false);
      updateFavicon();
      problemsRound();
    });
  }

  function scheduleNext(ok) {
    if (terminal) { return; }
    backoffIndex = ok ? -1 : Math.min(backoffIndex + 1, BACKOFF_STEPS_MS.length - 1);
    var delay = backoffIndex < 0 ? BASE_MS : BACKOFF_STEPS_MS[backoffIndex];
    backingOff = backoffIndex >= 0;
    nextDueAtMs = Date.now() + delay;
    startAgeTicker();
    clearTimeout(timer);
    timer = setTimeout(tick, delay);
    syncRefreshBtn();
  }

  // Immediately kick a fresh aggregate round (the operator clicked
  // Refresh). A click on a blocked button (isRefreshBlocked) still arrives
  // here and does nothing, so a manual click is an edge trigger with no queue
  // and no backoff reset.
  // A usage read that failed waits for its own next try, save one the page
  // says is waiting on a busy database: that is asked again beside the round.
  function kickRefresh() {
    if (isRefreshBlocked()) { return; }
    askBusyDatabase();
    clearTimeout(timer);
    tick();
  }

  // One aggregate round. The GET panels always render from it; the
  // QUERY aggregate is scheduled separately (its own cadence, its own
  // backoff), and is only nudged here so a healthy page keeps the visible
  // query-backed tab in step with the 5s poll. Its controller is
  // module-level so going terminal can abort it.
  var aggregateCtrl = null;

  function runRound() {
    var ctrl = new AbortController();
    aggregateCtrl = ctrl;
    var ticket = issueFetchTicket(AGGREGATE_FETCH, AGGREGATE_FETCH);
    return fetchStatus('/status', ctrl).then(function (agg) {
      if (aggregateCtrl === ctrl) { aggregateCtrl = null; }
      if (!fetchTicketIsCurrent(ticket)) { return { stale: true }; }
      if (agg.kind === 'forbidden') { enterTerminal(); return { terminal: true }; }
      if (agg.kind !== 'ok') {
        markTransport(agg.kind);
        markQuerySourcesTransport();
        return { ok: false };
      }
      isStatusFailing = false;
      // Each panel renders under its OWN error boundary: one malformed
      // same-version payload marks THAT source invalid_payload and leaves the
      // others -- and the round's 5s cadence -- untouched. Without this,
      // a single bad panel would reject the round and back off every source.
      GET_SOURCES.forEach(function (name) {
        renderPanelGuarded(name, getPanel(agg.json, name));
      });
      lastSuccess = new Date();
      // The config answer may have made known the set a held address value
      // waits on; settling it first lets the nudge below ask for the result.
      settleHeldAddress();
      // Nudge the visible query-backed tab so a healthy page keeps it in
      // step with the 5s poll. Skipped while one is already in flight, while
      // QUERY is backing off on its own clock, or when this selection has
      // already been fetched during the current cadence interval (a selection
      // change issues its own round, and a top-up on its heels is a duplicate).
      if (queryBackoffIndex < 0 && !queryInFlight() && queryNudgeDue()) { queryRound(); }
      return { ok: true };
    });
  }

  // ---- the problem list ------------------------------------------------

  // `/status/problems` rides the poll loop: every finished aggregate round
  // asks for it, whatever that round's outcome, and so does opening its view.
  // On load it waits for the first round, so that it never lands before the
  // sections drawn above it.
  // Its failures mark its own source alone and space out its own reads on the
  // shared ladder; no other source and no other schedule hears of them.
  var problemsCtrl = null;         // in-flight controller, for single-flight
  var problemsBackoffIndex = -1;
  var problemsDueAtMs = 0;         // no read before this instant
  // The server's code for a list it could not read names a database, and none
  // is read for this one, so the page shows a code of its own.
  var PROBLEMS_UNAVAILABLE = 'problems_unavailable';

  function wantsProblems() {
    return viewFor(activeTab).sources.indexOf(PROBLEMS_SOURCE) >= 0;
  }

  function problemsRound() {
    if (terminal || problemsCtrl || !wantsProblems() || performance.now() < problemsDueAtMs) { return; }
    var ctrl = new AbortController();
    problemsCtrl = ctrl;
    var ticket = issueFetchTicket(PROBLEMS_SOURCE, PROBLEMS_SOURCE);
    fetchStatus('/status/problems', ctrl).then(function (out) {
      if (problemsCtrl === ctrl) { problemsCtrl = null; }
      if (!fetchTicketIsCurrent(ticket)) { return; }
      if (out.kind === 'forbidden') { enterTerminal(); return; }
      noteProblemsRound(applyProblemsOutcome(out));
    });
  }

  // Returns whether the list was served, live or not readable by this page.
  function applyProblemsOutcome(out) {
    if (out.kind !== 'ok') {
      markSourceTransport(PROBLEMS_SOURCE);
      return false;
    }
    renderPanelGuarded(PROBLEMS_SOURCE, problemsEnvelope(out.json));
    return SOURCES[PROBLEMS_SOURCE].state !== 'unavailable';
  }

  function problemsEnvelope(env) {
    if (!env || !env.unavailable) { return env; }
    return {
      schema_version: env.schema_version,
      as_of: env.as_of,
      data: env.data,
      unavailable: PROBLEMS_UNAVAILABLE
    };
  }

  function noteProblemsRound(ok) {
    problemsBackoffIndex = ok ? -1 : Math.min(problemsBackoffIndex + 1, BACKOFF_STEPS_MS.length - 1);
    problemsDueAtMs = ok ? 0 : performance.now() + BACKOFF_STEPS_MS[problemsBackoffIndex];
  }
