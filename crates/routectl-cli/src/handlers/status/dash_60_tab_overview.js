  // ---- tab:overview ----------------------------------------------------

  // The coarsest bucket width that still reads as an hour of the day. Wider
  // grids label their busiest bucket by date instead.
  var HOUR_MS = 3600000;

  // A hole in the series grid: the server emits every bucket in the window,
  // traffic or not, so a jump wider than this many bucket widths means a
  // bucket is genuinely MISSING and the sparkline breaks rather than drawing
  // a line across it.
  var SERIES_GAP_FACTOR = 1.5;

  // How many provider cards the row shows before the rest collapse behind one
  // overflow card. Few providers is the common case, so the overflow rarely
  // engages -- but a machine with a dozen credentials must not push the KPI
  // grid off the first screen.
  var PROVIDER_CARD_CAP = 3;

  // The Providers section's head in every state.
  var PROVIDERS_TITLE = 'Providers';

  // The two timing columns are read over different requests, so a failing
  // group's latency can sit under its time to first token.
  var TTFT_POPULATION = 'over streamed successes';

  // How the cache hit share is computed, said on its tile and its column.
  var CACHE_HIT_METHOD = 'Reported hits and misses, weighted by prompt tokens.';

  // Whether the overflow list under the provider row is open. View state only:
  // it survives the per-poll rebuild and reaches no fetch.
  var providerOverflowOpen = false;

  // The last UNSCOPED Overview view: its `{groups, totals}` are the whole
  // provider row and the share each provider holds of it.
  //
  // A provider-scoped QUERY narrows `groups` to the one scoped provider, so the
  // scoped response alone cannot draw the row the scope was set from -- and the
  // design requires every card to stay on screen while scoped, so the operator
  // can move the scope or reset it there. Held from the unscoped read and
  // refreshed every time one lands, so the row is never older than the last
  // unscoped poll and never invented from the scoped totals: until one has
  // landed for the window, the aggregate card says it is not read and no
  // provider card claims a share.
  //
  // Keyed by the window it was read for: a retained row from another window
  // would put one window's shares beside another window's tiles.
  var providerRowView = null;
  var providerRowWindow = null;

  // The provider scope lives on the provider cards themselves (the aggregate
  // card is the reset), so this tab carries no separate scope strip. Those
  // cards are part of the query-backed content, so the view composes the
  // reset line beside this section for the case they are not drawn
  // (scopeRecovery).
  function buildOverview(rec) {
    return safeSection(rec, buildOverviewLive);
  }

  // The needs-attention list under Now's id prefix, so its item ids stay
  // `now-attention-<key>`.
  function nowAttentionSection(rec) {
    return attentionSection(rec, 'now');
  }

  // ---- accounts at a glance --------------------------------------------

  // Every subscription account in the current config, under each pool it
  // dispatches in; an account in no pool is a pool of its own. Read from the
  // accounts panel alone. API-key and cloud credentials report no usage
  // windows and are left to the Accounts view.
  //
  // Each window is the shared usage meter (usageMeter). A seat's login dot
  // follows loginKind, the same rule as the Accounts tag.
  function accountsGlanceSection(rec) {
    var data = rec.data;
    if (!isPlainObject(data) || !Array.isArray(data.accounts)) {
      throw new Error('accounts payload carries no account list');
    }
    var wrap = document.createElement('div');
    wrap.className = 'ovsection glance';
    var head = sectionHead('Accounts', 'Subscription logins');
    var detail = viewFor('accounts');
    if (detail) {
      var link = viewLink(detail);
      link.className = 'glance-link';
      head.appendChild(link);
    }
    wrap.appendChild(head);
    var pools = glancePools(data.accounts);
    var usablePools = poolsWithUsableLogin(data.accounts);
    if (!pools.length) {
      wrap.appendChild(attentionText('p', 'glance-none', 'No subscription login in this config.'));
      return wrap;
    }
    var grid = document.createElement('div');
    grid.className = 'glance-grid';
    var nowMs = panelNowMs(rec);
    pools.forEach(function (pool) {
      var poolHasUsable = pool.name === null ? null : usablePools[pool.name] === true;
      grid.appendChild(glancePool(pool, poolHasUsable, nowMs));
    });
    wrap.appendChild(grid);
    return wrap;
  }

  // Named pools first, by name, each listing its members in the panel's
  // account order; then each pool-less account as a pool of one.
  function glancePools(accounts) {
    var named = Object.create(null);
    var solo = [];
    accounts.forEach(function (row) {
      if (!isPlainObject(row) || row.subscription !== true) { return; }
      var pools = Array.isArray(row.pools) ? row.pools : [];
      if (!pools.length) {
        solo.push({ key: String(row.account), name: null, seats: [row] });
        return;
      }
      pools.forEach(function (p) {
        var name = String(p);
        if (!named[name]) { named[name] = { key: name, name: name, seats: [] }; }
        named[name].seats.push(row);
      });
    });
    return Object.keys(named).sort().map(function (k) { return named[k]; }).concat(solo);
  }

  function glancePool(pool, poolHasUsable, nowMs) {
    var prefix = pool.name === null ? 'now-solo-' : 'now-pool-';
    var id = prefix + idKey(pool.key);
    var card = markRefreshUnit(document.createElement('div'), id);
    card.id = id;
    card.className = 'glance-pool';
    var poolName = attentionText('div', 'glance-pool-name', pool.name === null ? 'No pool' : null);
    if (pool.name !== null) { poolName.appendChild(wordsThenName('Pool ', pool.name)); }
    card.appendChild(poolName);
    pool.seats.forEach(function (row) {
      card.appendChild(glanceSeat(row, id, poolHasUsable, nowMs));
    });
    return card;
  }

  function glanceSeat(row, poolId, poolHasUsable, nowMs) {
    var seat = document.createElement('div');
    seat.id = poolId + '-' + idKey(row.account);
    seat.className = 'glance-seat';
    seat.setAttribute('data-account', String(row.account));
    var head = document.createElement('div');
    head.className = 'glance-seat-head';
    head.appendChild(namedText('span', 'glance-seat-name', row.display_name));
    head.appendChild(glanceLogin(row.credential, poolHasUsable));
    seat.appendChild(head);
    seat.appendChild(glanceReading(row, nowMs));
    return seat;
  }

  // The login state: a dot, and a word only for a problem, so a calm row of
  // seats is dots alone and every bad state still names itself. A usable
  // login's word is visually hidden, Accounts' "logged in", so a screen
  // reader still hears the state. The daemon's cause and fix for a login
  // that needs one are the attention item's and the Accounts view's to show:
  // on Now one cause appears once.
  function glanceLogin(credential, poolHasUsable) {
    var c = isPlainObject(credential) ? credential : {};
    var span = document.createElement('span');
    span.className = 'glance-login glance-login--' + loginKind(c.state, poolHasUsable);
    var dot = document.createElement('span');
    dot.className = 'glance-login-dot';
    dot.setAttribute('aria-hidden', 'true');
    span.appendChild(dot);
    var word = loginWord(c.state, true);
    if (c.state === 'usable') {
      var spoken = srOnlyText(word);
      spoken.classList.add('glance-login-text');
      span.appendChild(spoken);
      return span;
    }
    span.appendChild(attentionText('span', 'glance-login-text',
      word === null ? 'login state unknown' : word));
    return span;
  }

  // What the account has reported: its windows, the statement that it
  // reports none, or that nothing was read since the restart. Never a meter
  // at zero standing in for a missing reading.
  function glanceReading(row, nowMs) {
    var windows = Array.isArray(row.windows) ? row.windows : [];
    if (row.report === 'windows' && windows.length) {
      var list = usageMeterList('glance-meters');
      windows.forEach(function (w) { list.appendChild(glanceMeter(w, nowMs)); });
      return list;
    }
    var text = row.report === 'no_windows' ? 'reports no usage windows' : NO_READING;
    return attentionText('div', 'glance-noreading', text);
  }

  // A window's used fraction and length are always sent with it; one missing
  // either throws to the section's invalid_payload card rather than drawing
  // a measured-looking 0% meter. A stale reading shows its age under the
  // reset; a fresh one keeps it to the tooltip and the spoken name.
  function glanceMeter(w, nowMs) {
    if (!isPlainObject(w) || !isFiniteNumber(w.used) || !isFiniteNumber(w.length_secs)) {
      throw new Error('accounts window carries no used fraction or length');
    }
    var age = glanceAge(w, nowMs);
    return usageMeter({
      label: windowLabel(w),
      used: w.used,
      reset: windowResetText(w.started, w.reset_at_ms, nowMs),
      stale: !!w.stale,
      reading: w.stale ? null : 'read ' + age,
      notes: w.stale ? [attentionText('span', 'glance-meter-age', 'Stale, ' + age)] : []
    });
  }

  function glanceAge(w, nowMs) {
    var age = ageSince(w.observed_at_ms, nowMs);
    return age === '-' ? 'age unknown' : age + ' ago';
  }

  // ---- end accounts at a glance ----------------------------------------

  // The live Overview: one query response feeds the provider cards, the eight
  // KPI tiles, and the eight per-tile sparklines. A live Overview payload
  // always carries the series its request shape asked for, so a missing one is
  // a malformed same-version payload -- the throw lands on safeSection and
  // degrades this section alone.
  function buildOverviewLive() {
    var view = querySeriesView();
    if (!view || !view.series) {
      throw new Error('overview query payload carries no series');
    }
    if (!hasQueryScope()) {
      providerRowView = view;
      providerRowWindow = selectedWindow;
    }
    if (num0(view.totals.requests) <= 0) {
      return providersEmpty(ledgerIsEmpty(view) ? firstRunEmpty() : overviewEmpty());
    }
    var row = providerRowWindow === selectedWindow ? providerRowView : null;
    var stack = tabStack();
    var isTotalRead = row !== null || !hasQueryScope();
    stack.appendChild(providerRowSection(row || view, isTotalRead));
    stack.appendChild(kpiSection(view));
    return stack;
  }

  // An empty window under the Providers head, where the provider cards, and
  // the host's loading and failure cards, carry it.
  function providersEmpty(emptyNode) {
    var wrap = document.createElement('div');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead(PROVIDERS_TITLE, null));
    wrap.appendChild(emptyNode);
    return wrap;
  }

  // The welcoming empty-ledger state: ONE state, never eight zero tiles and
  // never a flat zero sparkline.
  function overviewEmpty() {
    return emptyCard('No requests in this window',
      'Nothing was routed ' + WINDOW_SPAN[selectedWindow] +
      '. Pick a wider window, or send a request through the proxy.');
  }

  // Whether the ledger holds no request at all, as opposed to none in the
  // selected window or scope: the series answer's `earliest_ms` names the
  // ledger's first request whatever the window, and is null only for an
  // empty ledger. A scoped view keeps the scope's own empty state, so its
  // reset stays the one way out.
  function ledgerIsEmpty(view) {
    if (hasQueryScope()) { return false; }
    return view.earliest_ms === null;
  }

  // First run: nothing has ever been routed, so the one useful fact is where
  // to point a client. The address is the config panel's listener; while that
  // panel has no live answer the line is left out rather than guessed.
  function firstRunEmpty() {
    var card = emptyCard('No requests yet',
      'Point a client at this base URL; its requests show up here.');
    var url = clientBaseAddress();
    if (url) { card.querySelector('.empty-inner').appendChild(baseUrlLine(url)); }
    return card;
  }

  function clientBaseAddress() {
    var rec = SOURCES.config;
    if (rec.state !== 'live' || !rec.data || !rec.data.source) { return null; }
    var addr = rec.data.source.listen_addr;
    return addr ? 'http://' + String(addr) : null;
  }

  function baseUrlLine(url) {
    var line = document.createElement('div');
    line.className = 'empty-baseurl';
    var label = document.createElement('span');
    label.textContent = 'Base URL';
    line.appendChild(label);
    line.appendChild(copyableCode('code-inline', url));
    return line;
  }

  // Scope every figure on this tab to one provider. Picking a DIFFERENT provider
  // while scoped moves the scope rather than lifting it; the aggregate card
  // and the strip's reset (label null) lift the provider and the model scope
  // together. A view-state change: commitViewState re-issues the query
  // through the standard input-changed path (which aborts the in-flight
  // request and bumps the generation, so a late response for the previous
  // scope cannot repaint this one) and records it in the address.
  function onProviderScope(label, node) {
    if (label === null) {
      if (hasQueryScope()) {
        commitViewState({ scope: null, model: null });
        landScopeResetFocus(node);
      }
      return;
    }
    if (selectedProvider === label || !isScopeLabel(label)) { return; }
    commitViewState({ scope: label });
  }

  // A reset from the scope strip removes the strip, and the button with it,
  // so focus would fall to the page body: it lands on the pressed Group by
  // button where the view has one, else on the view's own pane. A reset
  // whose control is still on the page (the aggregate provider card) keeps
  // its focus, and focus already elsewhere is never moved.
  function landScopeResetFocus(node) {
    if (!node || node.isConnected || document.activeElement !== document.body) { return; }
    var pane = el('pane-' + activeTab);
    if (!pane) { return; }
    (pane.querySelector('.gbbtn[aria-pressed="true"]') || pane).focus();
  }

  // Whether the selection narrows the QUERY to one provider or one model.
  function hasQueryScope() {
    return !!selectedProvider || !!selectedModel;
  }

  // The strip's title for the selection's scope: "model X on provider Y",
  // or whichever of the two is set, each name as the config spells it.
  function scopeTitle() {
    var title = document.createDocumentFragment();
    if (selectedModel) {
      title.appendChild(wordsThenName('Scoped to model ', selectedModel));
      if (selectedProvider) { title.appendChild(wordsThenName(' on provider ', selectedProvider)); }
      return title;
    }
    title.appendChild(wordsThenName('Scoped to ', selectedProvider));
    return title;
  }

  function onProviderOverflow() {
    providerOverflowOpen = !providerOverflowOpen;
    renderActiveTab();
  }

  // The reset affordance of last resort: shown only when a scoped query has
  // nothing to draw: still out, unavailable or refused. The state card that
  // replaces the content then carries no provider card, so without it the
  // scope would be irreversible. The sentence waits until the read has ended
  // without data, and stands after the button so that its arrival does not
  // move it.
  function scopeRecovery() {
    var isWaiting = SOURCES[QUERY_SERIES_SOURCE].state === 'loading';
    var strip = scopeStrip('overview', isWaiting ? null : 'No data for this scope');
    var hint = strip.querySelector('.card-hint');
    if (hint) { hint.parentNode.appendChild(hint); }
    return strip;
  }

  // A scoped header naming the provider and model scope, carrying the
  // affordance that lifts both. Overview normally resets through its aggregate
  // provider card, so this serves Usage (which has no provider cards) and
  // Overview's recovery case.
  function scopeStrip(view, hint) {
    var wrap = document.createElement('div');
    wrap.className = 'ovsection';
    var head = sectionHead(scopeTitle(), hint);
    var title = head.querySelector('.card-title');
    title.id = scopeTitleId(view);
    title.tabIndex = -1;
    var reset = document.createElement('button');
    reset.type = 'button';
    reset.id = view + '-scope-reset';
    reset.className = 'scope-reset';
    reset.textContent = selectedModel ? 'All models and providers' : 'All providers';
    setAction(reset, 'provider-scope', null);
    head.appendChild(reset);
    wrap.appendChild(head);
    return wrap;
  }

  // The id of view `view`'s scope strip heading, the place a followed link
  // that sets the scope leaves focus.
  function scopeTitleId(view) {
    return view + '-scope-title';
  }

  // The provider row: the all-providers aggregate card, then the busiest
  // PROVIDER_CARD_CAP providers, then -- only when more remain -- one overflow
  // card whose expansion lists the rest. Cards, not a table: a provider is a
  // separate object an operator acts on.
  //
  // Every card stays visible while a provider is scoped (the scoped one is
  // highlighted), so the operator can move the scope or reset it from the same
  // row they set it in.
  //
  // Named for the ROW it draws, not for its subject: every dash_*.js part is
  // concatenated into one function scope, so a bare `providerSection` here would
  // collide with the Config tab's same-named table builder. The later
  // declaration wins for BOTH call sites, and Config's part is concatenated
  // after this one, so it is THIS tab that loses: its row call would run the
  // table builder and throw on the view it is handed, while Config keeps
  // rendering correctly.
  //
  // `isTotalRead` is false when `view` is itself scoped: its totals are then
  // the scope's, not every provider's.
  function providerRowSection(view, isTotalRead) {
    var wrap = markRefreshUnit(document.createElement('div'), 'providers');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead(PROVIDERS_TITLE, 'Click to scope'));
    var totalReq = isTotalRead ? num0(view.totals.requests) : null;
    var ranked = view.groups.slice().sort(function (a, b) {
      return num0(b.metrics.requests) - num0(a.metrics.requests);
    });
    var shown = ranked.slice(0, PROVIDER_CARD_CAP);
    var rest = ranked.slice(PROVIDER_CARD_CAP);
    var grid = document.createElement('div');
    grid.className = 'provgrid';
    grid.appendChild(isTotalRead ? aggregateCard(view.totals) : unreadAggregateCard());
    shown.forEach(function (g) {
      grid.appendChild(providerCard(g, totalReq));
    });
    if (rest.length) { grid.appendChild(overflowCard(rest, totalReq)); }
    wrap.appendChild(grid);
    if (rest.length && providerOverflowOpen) {
      wrap.appendChild(providerOverflowList(rest, totalReq));
    }
    return wrap;
  }

  // The leading card: the window's TOTALS, not a group -- one hundred percent of
  // the traffic by construction, and the affordance that lifts a provider scope.
  function aggregateCard(totals) {
    var card = provCardShell(null, totals, 'All providers',
      humanCount(totals.requests) + ' req', 100);
    card.classList.add('provcard--all');
    return card;
  }

  // The leading card before any unscoped read: a dash for the cost and why in
  // place of the requests, the reason in full aloud and on hover, and still
  // the way out of the scope.
  function unreadAggregateCard() {
    var card = provCardShell(null, null, 'All providers', 'not read while scoped', null);
    card.classList.add('provcard--all');
    var cost = card.querySelector('.provcard-cost');
    var facts = card.querySelector('.provcard-facts');
    var why = scopedOnlyText();
    [cost, facts].forEach(function (node) { node.setAttribute('aria-hidden', 'true'); });
    cost.title = why;
    facts.title = why;
    facts.parentNode.insertBefore(srOnlyText(why), facts.nextSibling);
    return card;
  }

  function scopedOnlyText() {
    return 'not read while scoped to one ' + (selectedProvider ? 'provider' : 'model');
  }

  // The share a count is of every provider's requests, null when that total
  // is not read.
  function requestShare(requests, totalReq) {
    if (totalReq === null) { return null; }
    return totalReq > 0 ? num0(requests) / totalReq * 100 : 0;
  }

  function providerCard(group, totalReq) {
    var m = group.metrics;
    var share = requestShare(m.requests, totalReq);
    return provCardShell(group.label, m, group.label,
      humanCount(m.requests) + ' req', share);
  }

  // The shared card face: name, cost, the design's two facts (requests and the
  // share of traffic they are) and the share bar, all inside the card's scope
  // button. The cost has no label here, so its figure's hover says how it is
  // estimated before what it leaves out, and the cost tile's label describes
  // the button. Null `m` is a cost not read; null `share` is a share of a
  // total not read, which draws neither a percentage nor a bar. The aggregate
  // card (null `label`) is the current choice only while nothing is scoped.
  function provCardShell(label, m, name, reqFact, share) {
    var scoped = label === null ? !hasQueryScope() : selectedProvider === label;
    var cardEl = document.createElement('div');
    cardEl.className = 'provcard' + (scoped ? ' provcard--on' : '');

    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = label === null ? 'overview-provider-all' : 'overview-provider-' + idKey(label);
    btn.className = 'provcard-scope';
    btn.setAttribute('aria-pressed', scoped ? 'true' : 'false');

    var nameEl = label === null || !isScopeLabel(label)
      ? attentionText('span', 'provcard-name', name)
      : namedText('span', 'provcard-name', name);
    nameEl.title = name;
    btn.appendChild(nameEl);

    var cost = document.createElement('span');
    cost.className = 'provcard-cost';
    if (m === null) {
      cost.appendChild(faintFigure('-'));
    } else {
      var fig = estimatedCostFigure(m);
      fig.title = fig.title ? COST_METHOD + '\n' + fig.title : COST_METHOD;
      cost.appendChild(fig);
    }
    btn.appendChild(cost);
    var missing = m === null ? null : pricesMissingNote(m);
    if (missing) { btn.appendChild(missing); }

    var facts = document.createElement('span');
    facts.className = 'provcard-facts';
    facts.textContent = share === null ? reqFact : reqFact + ' - ' + Math.round(share) + '%';
    btn.appendChild(facts);

    if (share !== null) { btn.appendChild(shareBar(share)); }
    if (label === null || isScopeLabel(label)) {
      setAction(btn, 'provider-scope', label);
      btn.setAttribute('aria-describedby', tileLabelId(COST_LABEL));
    } else {
      btn.disabled = true;
      btn.title = 'requests with no provider recorded - not a scope';
    }
    cardEl.appendChild(btn);
    return cardEl;
  }

  // The overflow card: how many providers are folded away, their combined
  // requests, and the control that lists them. Not a scope affordance -- a set
  // of providers is not a provider, and the QUERY scopes to one.
  function overflowCard(rest, totalReq) {
    var reqs = rest.reduce(function (a, g) { return a + num0(g.metrics.requests); }, 0);
    var share = requestShare(reqs, totalReq);
    var cardEl = document.createElement('div');
    cardEl.className = 'provcard provcard--more';
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'overview-provider-more';
    btn.className = 'provcard-scope';
    btn.setAttribute('aria-expanded', providerOverflowOpen ? 'true' : 'false');

    var nameEl = document.createElement('span');
    nameEl.className = 'provcard-name';
    nameEl.textContent = rest.length + phrase(rest.length, ' more provider', ' more providers');
    btn.appendChild(nameEl);

    var facts = document.createElement('span');
    facts.className = 'provcard-facts';
    facts.textContent = humanCount(reqs) + ' req - ' +
      (providerOverflowOpen ? 'hide' : 'show all');
    btn.appendChild(facts);

    if (share !== null) { btn.appendChild(shareBar(share)); }
    setAction(btn, 'provider-overflow', null);
    cardEl.appendChild(btn);
    return cardEl;
  }

  // The expanded overflow: the folded providers as their own cards, so a
  // provider reached through the overflow carries the same reading and the same
  // scope affordance as one on the row above.
  function providerOverflowList(rest, totalReq) {
    var grid = document.createElement('div');
    grid.className = 'provgrid provgrid--rest';
    rest.forEach(function (g) {
      grid.appendChild(providerCard(g, totalReq));
    });
    return grid;
  }

  // The eight KPI tiles, hairline-gridded so they read as facets of one
  // reading. Each carries its own sparkline over the SERVER's per-bucket
  // series -- no point is synthesized, and each is drawn at its own bucket
  // start rather than on an assumed stride.
  //
  // The provider scope is labeled HERE, directly above the grid, because these
  // are the figures the scope moves: a label further up the page would leave the
  // reader to remember which block it governs. The heading names the scope,
  // so it carries no hint.
  function kpiSection(view) {
    var t = view.totals;
    var series = view.series;
    var gap = num0(series.bucket_ms) * SERIES_GAP_FACTOR;
    var reqSpark = bucketSamples(series, function (m) { return m.requests; });
    var wrap = markRefreshUnit(document.createElement('div'), 'kpis');
    wrap.className = 'ovsection';
    if (hasQueryScope()) { wrap.appendChild(sectionHead(scopeTitle(), null)); }
    var grid = document.createElement('div');
    grid.className = 'kpigrid';
    [
      requestsTile(t, reqSpark, gap),
      ttftTile(t, series, gap),
      fallbackTile(t, series, gap),
      busiestTile(t, series, reqSpark, gap),
      tokensTile(t, series, gap),
      cacheTrafficTile(t, series, gap),
      cacheHitTile(t, series, gap),
      costTile(t, series, gap)
    ].forEach(function (tile) { grid.appendChild(tile); });
    wrap.appendChild(grid);
    return wrap;
  }

  // One sample per bucket, its value exactly as read: a bucket with nothing
  // reported stays null so its sparkline draws a gap, never a zero.
  function bucketSamples(series, read) {
    return series.buckets.map(function (b) {
      return { t: b.start_ms, v: read(b.metrics) };
    });
  }

  function requestsTile(t, reqSpark, gap) {
    return kpiTile('Requests',
      magSpan(t.requests),
      requestsLines(t),
      sparkline(reqSpark, gap));
  }

  function requestsLines(t) {
    var lines = document.createDocumentFragment();
    var note = requestsNote(t);
    if (note !== null) { lines.appendChild(subNote(note, num0(t.errors) > 0)); }
    lines.appendChild(earlyEndingLines(t, 'overview-requests'));
    return lines;
  }

  // Null when nothing succeeded or failed, or when nothing failed but some
  // requests were not sent: earlyEndingLines then says what happened.
  function requestsNote(t) {
    var errs = num0(t.errors);
    if (errs > 0) { return humanCount(errs) + phrase(errs, ' error', ' errors'); }
    return num0(t.ok) > 0 && num0(t.not_sent_total) === 0 ? 'no errors' : null;
  }

  // Time to first token at p50 over streamed successes, each bucket's own p50
  // under it. Which requests count is the label's tooltip; the line under
  // the figure is the tail, p90, when one was observed.
  function ttftTile(t, series, gap) {
    var p50 = msParts(t.ttft_p50_ms);
    var observed = num0(t.ttft_p50_ms) > 0;
    var p90 = msText(t.ttft_p90_ms);
    var note = !observed ? 'no streamed response' : (p90 === '-' ? '' : 'p90 ' + p90);
    return kpiTile(methodLabel('Time to first token (p50)', 'median ' + TTFT_POPULATION),
      figure(p50.v, p50.u, null),
      subNote(note, false),
      sparkArea(bucketSamples(series, function (m) { return m.ttft_p50_ms; }), gap));
  }

  function fallbackTile(t, series, gap) {
    var req = num0(t.requests), served = num0(t.fallback_served);
    var share = req > 0
      ? figure(String(Math.round(served / req * 100)), '%', null)
      : figure('-', null, null);
    return kpiTile('Served by fallback',
      share,
      subNote(req > 0 ? humanCount(served) + ' of ' + humanCount(req) + ' req' : '', false),
      sparkArea(bucketSamples(series, function (m) { return m.fallback_served; }), gap));
  }

  // The busiest bucket of the window, read off the same request series the
  // tile draws, so the peak and the curve cannot disagree.
  function busiestTile(t, series, reqSpark, gap) {
    var bucketMs = num0(series.bucket_ms);
    var peak = busiestBucket(series);
    var peakReq = peak ? num0(peak.metrics.requests) : 0;
    var req = num0(t.requests);
    return kpiTile('Busiest ' + (bucketMs <= HOUR_MS ? 'hour' : 'day'),
      figure(peak ? bucketLabel(peak.start_ms, bucketMs) : '-', null, null),
      subNote(peak
        ? humanCount(peakReq) + ' req - ' + (req > 0 ? Math.round(peakReq / req * 100) : 0) + '%'
        : 'no traffic', false),
      sparkArea(reqSpark, gap));
  }

  function busiestBucket(series) {
    var best = null;
    series.buckets.forEach(function (b) {
      if (!best || num0(b.metrics.requests) > num0(best.metrics.requests)) { best = b; }
    });
    return (best && num0(best.metrics.requests) > 0) ? best : null;
  }

  // An hour-grid bucket reads as an hour of its day; anything wider reads as
  // its day of the month, the form the reset text dates a day in. Both come
  // from the bucket's own start instant.
  function bucketLabel(startMs, bucketMs) {
    var d = new Date(num0(startMs));
    if (isNaN(d.getTime())) { return '-'; }
    if (bucketMs > 0 && bucketMs <= HOUR_MS) { return twoDigits(d.getHours()) + ':00'; }
    return d.getDate() + ' ' + RESET_MONTHS[d.getMonth()];
  }

  function tokensTile(t, series, gap) {
    var req = num0(t.requests);
    var inSpark = bucketSamples(series, function (m) { return m.input_tokens; });
    var outSpark = bucketSamples(series, function (m) { return m.output_tokens; });
    return kpiSplitTile('Tokens',
      [['In', magSpan(t.input_tokens), false], ['Out', magSpan(t.output_tokens), true]],
      subNote(humanCount(Math.round(num0(t.input_tokens) / req)) + ' in / ' +
        humanCount(Math.round(num0(t.output_tokens) / req)) + ' out avg/req', false),
      sparklinePair(inSpark, outSpark, gap));
  }

  // Cache volumes come from the ledger's own billed read and write counters,
  // never from a ratio of the input tokens.
  function cacheTrafficTile(t, series, gap) {
    var read = cacheReadTokens(t);
    var written = cacheWritten(t);
    var readSpark = bucketSamples(series, cacheReadTokens);
    var writeSpark = bucketSamples(series, cacheWritten);
    return kpiSplitTile('Cache traffic',
      [['Read', magSpan(read), false], ['Write', magSpan(written), true]],
      subNote(cacheAmplification(read, written), false),
      sparklinePair(readSpark, writeSpark, gap));
  }

  // Written cache volume is the write total, which spans every cache lifetime
  // and both ledger eras. The per-lifetime fields cover older rows only. With
  // no row reporting a write the total is null, never zero: a provider that
  // sent no write field has not been observed writing nothing, and magSpan
  // renders the null as the faint "-".
  function cacheWritten(m) {
    return num0(m.cache_write_present) > 0 ? num0(m.cache_write_tokens) : null;
  }

  // The note under both cache tiles when no request reported a cache read.
  var NO_CACHE_READ_NOTE = 'no cache read reported';

  // How many times over the window read back what it wrote. Undefined without
  // a reported read or without a write, so it says so instead.
  function cacheAmplification(read, written) {
    if (read === null) { return NO_CACHE_READ_NOTE; }
    if (written === null) { return 'no cache write reported'; }
    if (written <= 0) {
      return read > 0 ? 'read from an earlier window' : 'nothing written to cache yet';
    }
    return (read / written).toFixed(1) + 'x read amplification';
  }

  // How the share is computed is the label's tooltip, so the line under the
  // figure stays empty while there are hits.
  function cacheHitTile(t, series, gap) {
    var text = cacheHitText(t.cache_hit_pct);
    var shown = text === '-' ? figure('-', null, null)
      : figure(text.slice(0, text.length - 1), '%', null);
    return kpiTile(methodLabel('Cache hit', CACHE_HIT_METHOD),
      shown,
      subNote(cacheHitNote(t), false),
      sparkArea(bucketSamples(series, function (m) { return m.cache_hit_pct; }), gap));
  }

  // A share of zero is a measurement and says so. With no reported read there
  // is no share, which is not the same as no hits.
  function cacheHitNote(t) {
    if (cacheReadTokens(t) === null) { return NO_CACHE_READ_NOTE; }
    return t.cache_hit_pct === 0 ? 'no cache hits yet' : '';
  }

  // A tile label whose method is its hint, so the method reaches a keyboard
  // and a screen reader as well as a pointer. `drawnOnly` as in hintLabel.
  function methodLabel(label, method, drawnOnly) {
    return hintLabel(tileLabelId(label), label, method, drawnOnly);
  }

  function tileLabelId(label) {
    return 'overview-tile-' + idKey(label);
  }

  // The window's estimated cost, its trend drawn over the same figure per
  // bucket. The label's hint also names what the figure leaves out, for a
  // keyboard, which the figure's title does not reach.
  function costTile(t, series, gap) {
    return kpiTile(methodLabel(COST_LABEL, COST_METHOD, leftOutText(t)),
      estimatedCostFigure(t),
      pricesMissingNote(t) || subNote('', false),
      sparkArea(bucketSamples(series, estimatedCost), gap));
  }

  function kpiTile(label, valueNode, subNode, sparkNode) {
    var tile = document.createElement('div');
    tile.className = 'kpi';
    var l = document.createElement('div');
    l.className = 'kpi-label';
    if (label instanceof Node) { l.appendChild(label); } else { l.textContent = label; }
    var v = document.createElement('div');
    v.className = 'kpi-value';
    v.appendChild(valueNode);
    var s = document.createElement('div');
    s.className = 'kpi-sub';
    s.appendChild(subNode);
    tile.appendChild(l);
    tile.appendChild(v);
    tile.appendChild(s);
    tile.appendChild(sparkNode);
    return tile;
  }

  // A tile carrying TWO figures of one reading (in/out, read/write), each
  // keyed to the hue its series is drawn in.
  function kpiSplitTile(label, halves, subNode, sparkNode) {
    var split = document.createElement('div');
    split.className = 'kpi-split';
    halves.forEach(function (half) {
      var col = document.createElement('div');
      col.className = 'kpi-half';
      var key = document.createElement('span');
      key.className = 'kpi-key';
      var dot = document.createElement('span');
      dot.className = 'kpi-dot' + (half[2] ? ' kpi-dot--b' : '');
      key.appendChild(dot);
      key.appendChild(document.createTextNode(half[0]));
      var v = document.createElement('span');
      v.className = 'kpi-halfvalue';
      v.appendChild(half[1]);
      col.appendChild(key);
      col.appendChild(v);
      split.appendChild(col);
    });
    return kpiTile(label, split, subNode, sparkNode);
  }
  // ---- end tab:overview ------------------------------------------------

