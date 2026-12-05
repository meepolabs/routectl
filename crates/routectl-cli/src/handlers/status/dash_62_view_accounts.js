  // ---- view:accounts ---------------------------------------------------

  // Every configured credential from /status/accounts, grouped by the pools
  // that dispatch on it, plus the two background drivers that keep the
  // logins fresh and read their usage. Read as the daemon sent it: the
  // login cause and fix, each window's length, use, reset, age, stale and
  // kept flags, and each seat's placement rank and reason are the panel's;
  // the page adds only how far an instant is from the panel's own as_of and
  // how many seats a ranking holds. A pool header's usable count comes from
  // the health panel, read through acctPoolCounts so a dark health source
  // costs that count alone. Each row's traffic over the selected range comes
  // from the seat-grouped QUERY, read through acctSeatTraffic on the same
  // terms; it is the only part of a row the range picker moves.

  // A window this full reads amber, and red once at or over its limit. The
  // same line the needs-attention list draws for a nearly used window.
  var ACCT_NEAR_LIMIT = 0.9;

  var ACCT_SECOND_MS = 1000;
  var ACCT_MINUTE_MS = 60000;
  var ACCT_HOUR_MS = 3600000;
  var ACCT_DAY_MS = 86400000;

  // The words for each credential state; a token this build does not know
  // is shown as sent, neutrally.
  var ACCT_LOGIN_WORDS = {
    usable: 'usable',
    unusable: 'unusable',
    parked: 'parked',
    not_built: 'not built'
  };

  // The usage poll's applicability, in words, for the states worth a line.
  // Every one is neutral: the needs-attention list, not this line, says
  // when a poll is a problem. An account the poll does not read draws no
  // line: its card already says it has no usage windows.
  var ACCT_POLL_WORDS = {
    awaiting_login: 'usage poll waits for a fresh login',
    off: 'usage poll off'
  };
  var ACCT_POLL_UNREAD = 'not_polled';

  // The last poll's result, in words: what the attempt did, and for a
  // failure, why. A token this build does not know is shown as sent; any
  // result but a plain accepted read also carries its token as the line's
  // title.
  var ACCT_POLL_RESULT_WORDS = {
    accepted: 'read accepted',
    no_windows: 'read, no usage windows',
    token_not_ready: 'skipped (no usable access token)',
    paused: 'deferred (provider asked to wait)',
    redirect: 'failed (redirected)',
    auth: 'failed (access refused)',
    http: 'failed (HTTP error)',
    timeout: 'failed (timed out)',
    transport: 'failed (connection error)',
    too_large: 'failed (answer too large)',
    malformed: 'failed (answer not understood)',
    superseded: 'dropped (login changed)'
  };

  var ACCT_SOURCE_WORDS = {
    poll: 'from the usage poll',
    response: 'from a response'
  };

  // Why a seat stands where it does in a placement ranking, in words: the
  // standing reasons first, then the refusals that leave a seat unranked. A
  // token this build does not know is shown as sent, neutrally; the token
  // itself rides in the title for copying.
  var ACCT_REASON_WORDS = {
    overage: 'billing beyond its included usage',
    no_cap: 'reports no usage limits',
    no_reading: 'no usage reading yet',
    stale_reading: 'its usage reading is stale',
    low_room: 'little room left in a usage window',
    pace: 'ranked on usage pace',
    unstarted: 'its usage windows have not started',
    credential_unusable: 'its login is not usable',
    account_parked: 'parked after an upstream refusal',
    breaker_open: 'breaker open after repeated failures',
    rate_limited: 'rate limited'
  };

  // The standing reasons of a seat the pace rule ranks among its roomy
  // peers. On a normal day every seat reads one of these, usually tied
  // first, so such a standing carries nothing worth a line.
  var ACCT_ROUTINE_REASONS = { pace: true, unstarted: true, no_cap: true };

  // ---- drivers -----------------------------------------------------------

  function accountsDriverSection(rec) {
    var data = rec.data;
    if (!isPlainObject(data.refresh_driver) || !isPlainObject(data.poll_driver)) {
      throw new Error('accounts payload carries no driver health');
    }
    var nowMs = panelNowMs(rec);
    var wrap = markRefreshUnit(document.createElement('div'), 'accounts-drivers');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead('Background jobs', 'since restart'));
    var list = document.createElement('div');
    list.className = 'acct-drivers';
    list.appendChild(acctDriverCard('refresh', 'Credential refresh', data.refresh_driver, nowMs));
    list.appendChild(acctDriverCard('poll', 'Usage poll', data.poll_driver, nowMs));
    wrap.appendChild(list);
    return wrap;
  }

  // A stopped driver reads amber: nothing keeps its seats' logins or
  // readings fresh while it is down.
  function acctDriverCard(key, name, driver, nowMs) {
    var running = driver.running === true;
    var cardEl = document.createElement('div');
    cardEl.id = 'accounts-driver-' + key;
    cardEl.className = 'acct-driver acct-driver--' + (running ? 'running' : 'stopped');
    var head = document.createElement('div');
    head.className = 'acct-driver-head';
    head.appendChild(acctText('span', 'acct-driver-name', name));
    head.appendChild(acctText('span', 'acct-driver-state', running ? 'running' : 'stopped'));
    cardEl.appendChild(head);
    var pairs = [['last sweep', acctStamp(driver.last_sweep_ms, nowMs), acctSweepsText(driver.sweeps)]];
    if (driver.last_good_sweep_ms !== driver.last_sweep_ms) {
      pairs.push(['last clean sweep', acctStamp(driver.last_good_sweep_ms, nowMs)]);
    }
    pairs.push(['retryable failures', acctCountNode(driver.transient)]);
    pairs.push(['permanent failures', acctCountNode(driver.definitive)]);
    cardEl.appendChild(buildDefList(pairs));
    return cardEl;
  }

  // The running total of sweeps, as the last sweep's hint.
  function acctSweepsText(sweeps) {
    var text = acctCountText(sweeps);
    return text === '-' ? null : text + (text === '1' ? ' sweep' : ' sweeps') + ' since restart';
  }

  function acctStamp(ms, nowMs) {
    var ago = acctAgo(ms, nowMs);
    return ago === null ? faintFigure('never') : document.createTextNode(ago);
  }

  // A count as text; an absent one is a dash, never a zero.
  function acctCountText(v) {
    return (v === null || v === undefined || !isFinite(Number(v))) ? '-' : String(Number(v));
  }

  function acctCountNode(v) {
    var text = acctCountText(v);
    return text === '0' ? faintFigure('0') : figure(text, null, null);
  }

  // ---- accounts by pool --------------------------------------------------

  function accountsPoolSection(rec) {
    var rows = rec.data.accounts;
    if (!Array.isArray(rows)) { throw new Error('accounts payload carries no account list'); }
    rows.forEach(acctCheckRow);
    var wrap = markRefreshUnit(document.createElement('div'), 'accounts-pools');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead('Accounts by pool', acctPoolsHint(rows)));
    if (!rows.length) {
      wrap.appendChild(emptyCard('No credential configured',
        'Every account a provider entry names appears here with its login state and ' +
        'its usage windows.'));
      return wrap;
    }
    var ctx = {
      nowMs: panelNowMs(rec),
      traffic: acctSeatTraffic(SOURCES[QUERY_SEATS_SOURCE]),
      places: acctPlacementIndex(rec.data.placement),
      usablePools: poolsWithUsableLogin(rows)
    };
    var counts = acctPoolCounts(SOURCES.health);
    acctPoolNames(rows).forEach(function (pool) {
      var members = rows.filter(function (row) { return row.pools.indexOf(pool) >= 0; });
      wrap.appendChild(acctPoolGroup(pool, members, counts, ctx));
    });
    var loose = rows.filter(function (row) { return !row.pools.length; });
    if (loose.length) { wrap.appendChild(acctLooseGroup(loose, ctx)); }
    if (hasApiPriceStar(wrap)) { wrap.appendChild(acctApiPriceNote()); }
    return wrap;
  }

  // Why an account shows twice, said only when one does.
  function acctPoolsHint(rows) {
    var shared = rows.some(function (row) { return Array.isArray(row.pools) && row.pools.length > 1; });
    return shared ? 'listed under each of its pools' : null;
  }

  // The one note under the pools that explains the API-price star on any
  // traffic line above it.
  function acctApiPriceNote() {
    var note = acctText('p', 'footnote', API_PRICE_NOTE);
    note.id = 'accounts-api-price-note';
    return note;
  }

  // The shape every row must have before any of it is drawn: a row missing
  // its key, its window list or its standing is a malformed payload.
  function acctCheckRow(row) {
    if (!isPlainObject(row) || typeof row.account !== 'string' ||
        typeof row.provider_entry !== 'string' || !Array.isArray(row.windows) ||
        !Array.isArray(row.pools) || !isPlainObject(row.credential) ||
        !isPlainObject(row.poll)) {
      throw new Error('accounts payload carries a malformed account row');
    }
  }

  // Every pool any row names, sorted, so the groups keep their order across
  // refreshes whatever order the rows arrive in.
  function acctPoolNames(rows) {
    var seen = Object.create(null);
    var names = [];
    rows.forEach(function (row) {
      row.pools.forEach(function (pool) {
        if (seen[pool]) { return; }
        seen[pool] = true;
        names.push(String(pool));
      });
    });
    return names.sort();
  }

  // Each pool's usable and configured seat counts from the health panel, or
  // null when that source carries nothing renderable. Guarded as safeSection
  // guards a section: a throw is recorded against health, and the headers
  // say the count is not available while the rows keep rendering.
  function acctPoolCounts(rec) {
    if (stateCard(rec)) { return null; }
    try {
      var pools = rec.data.pools;
      if (!Array.isArray(pools)) { throw new Error('health payload carries no pools'); }
      var byPool = Object.create(null);
      pools.forEach(function (p) { byPool[String(p.pool)] = p; });
      markRenderAttempt(rec.name);
      return byPool;
    } catch (e) {
      recordRenderFault(rec.name);
      return null;
    }
  }

  function acctUsableText(pool, counts) {
    if (!counts) { return 'usable count not available'; }
    var p = counts[pool];
    if (!p) { return 'usable count not reported'; }
    return acctCountText(p.eligible) + ' of ' + acctCountText(p.configured) + ' usable';
  }

  function acctPoolGroup(pool, members, counts, ctx) {
    var group = document.createElement('div');
    group.id = 'accounts-pool-' + idKey(pool);
    group.className = 'acct-pool';
    group.appendChild(sectionHead(pool, acctUsableText(pool, counts)));
    var list = document.createElement('div');
    list.className = 'acct-list';
    members.forEach(function (row) {
      list.appendChild(acctRow(row, 'accounts-row-' + idKey(pool) + '-' + idKey(row.account), ctx, pool));
    });
    group.appendChild(list);
    return group;
  }

  function acctLooseGroup(rows, ctx) {
    var group = document.createElement('div');
    group.id = 'accounts-nopool';
    group.className = 'acct-pool';
    group.appendChild(sectionHead('Not in a pool', null));
    var list = document.createElement('div');
    list.className = 'acct-list';
    rows.forEach(function (row) {
      list.appendChild(acctRow(row, 'accounts-row-' + idKey(row.account), ctx, null));
    });
    group.appendChild(list);
    return group;
  }

  // ---- one account ---------------------------------------------------------

  // One account under `pool` (null for no pool), its own refresh unit: a
  // selection inside its fix holds this row alone while the rest of the list
  // keeps updating.
  function acctRow(row, id, ctx, pool) {
    var cred = row.credential;
    var rowEl = markRefreshUnit(document.createElement('div'), id);
    rowEl.id = id;
    var kind = loginKind(cred.state, pool === null ? null : ctx.usablePools[pool] === true);
    rowEl.className = 'acct-row acct-row--' + kind;
    rowEl.appendChild(acctHead(row, kind));
    var cause = acctCauseText(cred);
    if (cause) { rowEl.appendChild(acctText('div', 'acct-cause', cause)); }
    if (cred.fix) { rowEl.appendChild(acctFix(cred.fix)); }
    if (cred.remediation) { rowEl.appendChild(acctRemediation(cred.remediation)); }
    rowEl.appendChild(acctWindows(row, id, ctx.nowMs));
    var placement = acctRowPlacement(row, ctx.places);
    if (placement) { rowEl.appendChild(placement); }
    rowEl.appendChild(acctTrafficLine(row, ctx.traffic, id + '-traffic'));
    var poll = acctPollLine(row, ctx.nowMs);
    if (poll) { rowEl.appendChild(poll); }
    return rowEl;
  }

  // An unusable seat is unranked for the reason its cause line already
  // gives, so it draws no placement line.
  function acctRowPlacement(row, places) {
    if (row.credential.state === 'unusable' || !places[row.account]) { return null; }
    return acctPlacement(places[row.account]);
  }

  // "provider_entry (login_label)", or the entry alone for an unlabeled
  // credential. The account key other panels join on rides in the title.
  function acctHead(row, kind) {
    var head = document.createElement('div');
    head.className = 'acct-head';
    var name = acctText('span', 'acct-name', row.login_label
      ? row.provider_entry + ' (' + row.login_label + ')'
      : row.provider_entry);
    name.title = row.account;
    head.appendChild(name);
    head.appendChild(acctText('span', 'acct-login acct-login--' + kind,
      acctLoginWord(row.credential.state, row.subscription === true)));
    return head;
  }

  function acctLoginWord(state, subscription) {
    if (state === 'usable' && subscription) { return 'logged in'; }
    return Object.prototype.hasOwnProperty.call(ACCT_LOGIN_WORDS, state)
      ? ACCT_LOGIN_WORDS[state]
      : String(state);
  }

  // The daemon's plain-words cause (a park's already says when it is tried
  // again), then when it began. An unbuilt account has no router state
  // at all, which is said rather than left blank.
  function acctCauseText(cred) {
    if (cred.state === 'not_built') {
      return 'provider failed to build; no router state';
    }
    var parts = [];
    if (cred.cause) { parts.push(String(cred.cause)); }
    if (acctHasNumber(cred.since_ms)) { parts.push('since ' + fmtTs(Number(cred.since_ms))); }
    return parts.join(' - ');
  }

  // The fix is the line to run, so it carries the row's emphasis and is a
  // copyable code element: Tab reaches it, and Ctrl+A then Ctrl+C copy it.
  function acctFix(fix) {
    var wrap = document.createElement('div');
    wrap.className = 'acct-fix';
    wrap.appendChild(acctText('span', 'acct-label', 'fix'));
    wrap.appendChild(copyableCode('acct-fix-code', fix));
    return wrap;
  }

  // A correction no single command makes is an instruction in words, so it
  // is plain text, never a code element offered for copying.
  function acctRemediation(text) {
    var wrap = document.createElement('div');
    wrap.className = 'acct-fix acct-remediation';
    wrap.appendChild(acctText('span', 'acct-label', 'fix'));
    wrap.appendChild(acctText('span', 'acct-remediation-text', String(text)));
    return wrap;
  }

  // ---- windows -------------------------------------------------------------

  // Every window the account's reading holds, or the reason there is none:
  // a provider that reports no usage windows says so, and a subscription seat
  // with no reading says that, never a meter at zero.
  function acctWindows(row, rowId, nowMs) {
    var wrap = document.createElement('div');
    wrap.className = 'acct-wins';
    if (row.windows.length) {
      row.windows.forEach(function (w) {
        var key = String(w.length_secs) + ':' + (w.scope === null || w.scope === undefined ? '' : w.scope);
        wrap.appendChild(acctWindow(w, rowId + '-win-' + idKey(key), nowMs));
      });
      return wrap;
    }
    wrap.appendChild(acctText('div', 'acct-nowin', acctNoWindowText(row)));
    return wrap;
  }

  function acctNoWindowText(row) {
    if (row.subscription !== true) { return 'no usage windows'; }
    if (row.report === 'no_windows') { return 'last reading had no usage windows'; }
    return 'no reading yet';
  }

  function acctWindow(w, id, nowMs) {
    var used = acctHasNumber(w.used) ? Number(w.used) : NaN;
    var level = acctLevel(used);
    var winEl = document.createElement('div');
    winEl.id = id;
    winEl.className = 'acct-win acct-win--' + level + (w.stale === true ? ' acct-win--stale' : '');
    winEl.appendChild(acctText('span', 'acct-win-label', acctWindowLabel(w)));
    winEl.appendChild(acctUsedFigure(used));
    if (level !== 'calm') {
      winEl.appendChild(acctText('span', 'acct-win-level', level === 'full' ? 'at limit' : 'nearly used'));
    }
    winEl.appendChild(acctWindowTrack(w, used, nowMs));
    var meta = acctWindowMeta(w);
    if (meta) { winEl.appendChild(meta); }
    return winEl;
  }

  function acctLevel(used) {
    if (!isFinite(used)) { return 'calm'; }
    if (used >= 1) { return 'full'; }
    return used > ACCT_NEAR_LIMIT ? 'near' : 'calm';
  }

  // The window named by its reported length, never by its provider: the
  // same vendor's windows differ by plan.
  function acctWindowLabel(w) {
    var label = acctLengthText(Number(w.length_secs));
    return (w.scope === null || w.scope === undefined) ? label : label + ' - ' + w.scope;
  }

  function acctLengthText(secs) {
    if (!isFinite(secs) || secs <= 0) { return 'window of unknown length'; }
    var ms = secs * ACCT_SECOND_MS;
    if (ms % ACCT_DAY_MS === 0) { return acctUnits(ms / ACCT_DAY_MS, ' day', ' days'); }
    if (ms % ACCT_HOUR_MS === 0) { return (ms / ACCT_HOUR_MS) + ' h'; }
    if (ms % ACCT_MINUTE_MS === 0) { return (ms / ACCT_MINUTE_MS) + ' min'; }
    return secs + ' s';
  }

  function acctUnits(n, one, many) { return n + (n === 1 ? one : many); }

  // The used share alone: the room left is always its complement, so it is
  // not repeated.
  function acctUsedFigure(used) {
    var wrap = document.createElement('span');
    wrap.className = 'acct-win-used';
    wrap.appendChild(isFinite(used)
      ? figure(String(Math.round(used * 100)), '%', null)
      : faintFigure('-'));
    wrap.appendChild(document.createTextNode(' used'));
    return wrap;
  }

  // The bar with the reset beside it. For a fresh reading, how old it is and
  // where it came from rides in the tooltip and the spoken name; a stale
  // one shows them on the line below instead.
  function acctWindowTrack(w, used, nowMs) {
    var track = document.createElement('div');
    track.className = 'acct-win-track';
    if (isFinite(used)) { track.appendChild(shareBar(used * 100)); }
    track.appendChild(acctText('span', 'acct-win-reset', acctResetText(w, nowMs)));
    if (w.stale !== true) {
      var reading = acctReadingText(w);
      track.title = reading;
      track.appendChild(srOnlyText(' - ' + reading));
    }
    return track;
  }

  // A line under the bar only when the reading needs a word: a stale one
  // shows its age and source with the stale mark, and a window kept from an
  // earlier report says so. Null for a fresh reading.
  function acctWindowMeta(w) {
    if (w.stale !== true && w.kept !== true) { return null; }
    var meta = document.createElement('div');
    meta.className = 'acct-win-meta';
    if (w.stale === true) {
      meta.appendChild(acctText('span', 'acct-win-read', acctReadingText(w)));
      meta.appendChild(acctText('span', 'acct-stale', 'stale'));
    }
    if (w.kept === true) { meta.appendChild(acctText('span', 'acct-kept', 'from an earlier report')); }
    return meta;
  }

  function acctResetText(w, nowMs) {
    var text = windowResetText(w.started, w.reset_at_ms, nowMs);
    return text === null ? 'reset time not reported' : text;
  }

  function acctReadingText(w) {
    var age = acctHasNumber(w.age_ms) ? 'read ' + acctSpanText(Number(w.age_ms)) + ' ago' : 'age unknown';
    var source = Object.prototype.hasOwnProperty.call(ACCT_SOURCE_WORDS, w.source)
      ? ACCT_SOURCE_WORDS[w.source]
      : 'from ' + w.source;
    return age + ' - ' + source;
  }

  // ---- placement rank ------------------------------------------------------

  // Each account's entries in the placement ranking, by its exact account
  // key: one per pool and upstream model that ranks it, in the panel's
  // order, each the seat beside the ranking it stands in. A member that
  // forwards the client's credential names no account and lands on no row.
  // A panel without a ranking ranks nothing. A ranking with no seats, or
  // naming one account twice, has no "rank N of M" that reads true, so it
  // is a malformed payload rather than a line drawn twice or not at all.
  function acctPlacementIndex(placement) {
    var byAccount = Object.create(null);
    if (placement === undefined || placement === null) { return byAccount; }
    if (!isPlainObject(placement) || !Array.isArray(placement.pools)) {
      throw new Error('accounts payload carries a malformed placement');
    }
    placement.pools.forEach(function (entry) {
      if (!isPlainObject(entry) || !Array.isArray(entry.seats) || !entry.seats.length) {
        throw new Error('accounts payload carries a malformed placement');
      }
      var ranked = Object.create(null);
      entry.seats.forEach(function (seat) {
        if (!isPlainObject(seat) || typeof seat.account !== 'string') { return; }
        if (ranked[seat.account]) {
          throw new Error('accounts payload ranks one account twice in a placement');
        }
        ranked[seat.account] = true;
        var list = byAccount[seat.account] || (byAccount[seat.account] = []);
        list.push({ ranking: entry, seat: seat });
      });
    });
    return byAccount;
  }

  // The seat's standing, one pool at a time, told only where the pool holds
  // it back or leaves it unranked: a routine standing draws no line. Where
  // every model of a pool holds the seat back, a standing several share is
  // said once without naming them and only the models that differ are
  // listed by name; otherwise each model that holds it back is its own line.
  // Null when no line is left to show.
  function acctPlacement(places) {
    var lines = [];
    acctPlacesByPool(places).forEach(function (poolPlaces) {
      lines = lines.concat(acctPoolPlaceLines(poolPlaces));
    });
    if (!lines.length) { return null; }
    var wrap = document.createElement('div');
    wrap.className = 'acct-place';
    wrap.appendChild(acctText('span', 'acct-label', 'placement'));
    var list = document.createElement('div');
    list.className = 'acct-place-list';
    lines.forEach(function (line) { list.appendChild(line); });
    wrap.appendChild(list);
    return wrap;
  }

  // The places grouped by pool, each pool where its first ranking stood.
  function acctPlacesByPool(places) {
    var byPool = Object.create(null);
    var order = [];
    places.forEach(function (place) {
      var pool = String(place.ranking.pool);
      if (!byPool[pool]) {
        byPool[pool] = [];
        order.push(pool);
      }
      byPool[pool].push(place);
    });
    return order.map(function (pool) { return byPool[pool]; });
  }

  // One pool's lines. An unnamed line stands for every model not named
  // beside it, so it is drawn only when no model of the pool is routine.
  function acctPoolPlaceLines(places) {
    var held = places.filter(acctHeldBack);
    if (held.length < places.length) {
      return held.map(function (place) { return acctPlaceEntry(place, true); });
    }
    var common = acctCommonStanding(places);
    var lines = [];
    var shared = places.filter(function (place) { return acctStanding(place) === common; });
    if (shared.length) { lines.push(acctPlaceEntry(shared[0], false)); }
    places.forEach(function (place) {
      if (acctStanding(place) !== common) { lines.push(acctPlaceEntry(place, true)); }
    });
    return lines;
  }

  // Unranked, or ranked for a reason other than a routine one. A token this
  // build has no words for is not known to be routine, so it is told.
  function acctHeldBack(place) {
    var reason = String(place.seat.reason);
    return !acctHasNumber(place.seat.rank) ||
      !Object.prototype.hasOwnProperty.call(ACCT_ROUTINE_REASONS, reason);
  }

  // The standing most of the pool's models share, the first such in panel
  // order on a tie; a single ranking is its own. Null when no two share one.
  function acctCommonStanding(places) {
    if (places.length === 1) { return acctStanding(places[0]); }
    var counts = Object.create(null);
    var best = null;
    places.forEach(function (place) {
      var key = acctStanding(place);
      counts[key] = (counts[key] || 0) + 1;
      if (best === null || counts[key] > counts[best]) { best = key; }
    });
    return counts[best] > 1 ? best : null;
  }

  function acctStanding(place) {
    return acctRankText(place) + ' | ' + String(place.seat.reason);
  }

  function acctRankText(place) {
    return acctHasNumber(place.seat.rank)
      ? 'rank ' + Number(place.seat.rank) + ' of ' + place.ranking.seats.length
      : 'not ranked';
  }

  // "rank N of M in <pool>[ for <model>] - <reason>"; an unranked seat says
  // so with its reason and no number.
  function acctPlaceEntry(place, withModel) {
    var line = document.createElement('div');
    line.className = 'acct-place-entry';
    line.appendChild(acctText('span', 'acct-place-rank', acctRankText(place)));
    line.appendChild(document.createTextNode(' in '));
    line.appendChild(acctText('span', 'acct-place-key', place.ranking.pool));
    if (withModel) {
      line.appendChild(document.createTextNode(' for '));
      line.appendChild(acctText('span', 'acct-place-key', place.ranking.model));
    }
    line.appendChild(document.createTextNode(' - '));
    var token = String(place.seat.reason);
    var reason = acctText('span', 'acct-place-reason',
      Object.prototype.hasOwnProperty.call(ACCT_REASON_WORDS, token) ? ACCT_REASON_WORDS[token] : token);
    reason.title = token;
    line.appendChild(reason);
    return line;
  }

  // ---- traffic in the selected range --------------------------------------

  // The seat-grouped answer as metrics by exact account key, or the reason
  // there is none. A group whose account is null (the unattributed rows) or
  // names no configured account (a retired login) has no row to land on.
  // Guarded as acctPoolCounts guards health: an answer that is not current,
  // or not grouped by seat, costs the traffic lines alone.
  function acctSeatTraffic(rec) {
    if (rec.state === 'loading') { return { note: 'loading', byAccount: null, stale: false }; }
    var view = queryViewOf(rec.name);
    if (!view) { return { note: 'not available', byAccount: null, stale: false }; }
    try {
      var byAccount = Object.create(null);
      rec.data.groups.forEach(function (g, i) {
        if (!Object.prototype.hasOwnProperty.call(g, 'account')) {
          throw new Error('query payload is not grouped by seat');
        }
        if (typeof g.account === 'string') { byAccount[g.account] = view.groups[i].metrics; }
      });
      markRenderAttempt(rec.name);
      return { note: null, byAccount: byAccount, stale: rec.state === 'stale' };
    } catch (e) {
      recordRenderFault(rec.name);
      return { note: 'not available', byAccount: null, stale: false };
    }
  }

  function acctTrafficLine(row, traffic, id) {
    var line = document.createElement('div');
    line.id = id;
    line.className = 'acct-traffic' + (traffic.stale ? ' acct-traffic--stale' : '');
    line.appendChild(acctText('span', 'acct-label', 'traffic'));
    var m = traffic.byAccount ? traffic.byAccount[row.account] : null;
    if (!m) {
      line.appendChild(acctText('span', 'acct-traffic-note', traffic.note || acctNoTrafficText()));
      return line;
    }
    var req = document.createElement('span');
    req.className = 'acct-traffic-req';
    req.appendChild(figure(humanCount(m.requests), null, null));
    req.appendChild(document.createTextNode(' req'));
    line.appendChild(req);
    line.appendChild(acctCostNode(m));
    if (traffic.stale) { line.appendChild(acctText('span', 'acct-stale', 'stale')); }
    return line;
  }

  // A configured account with no seat group carried nothing in the range,
  // which is said in words, never as a zero count.
  function acctNoTrafficText() {
    var through = selectedProvider ? ' through ' + selectedProvider : '';
    return 'no traffic' + through + ' ' + WINDOW_SPAN[selectedWindow];
  }

  // The account's estimated cost, the one figure every view draws.
  function acctCostNode(m) {
    var cost = document.createElement('span');
    cost.className = 'acct-traffic-cost';
    cost.appendChild(estimatedCostFigure(m));
    return cost;
  }

  // ---- usage poll ----------------------------------------------------------

  // The poll line, only when it says something the windows do not: a poll
  // that brought the reading shown, with no failing run, draws none, since
  // the windows already carry the read's age. The last result's token, for
  // any result but a plain accepted read, is the line's title and visually
  // hidden text, as Now carries an attention item's raw token.
  function acctPollLine(row, nowMs) {
    var text = acctPollText(row, nowMs);
    if (text === null) { return null; }
    var line = document.createElement('div');
    line.className = 'acct-poll';
    line.textContent = text;
    var raw = acctPollRawToken(row.poll);
    if (raw !== null) {
      line.title = raw;
      line.appendChild(rawTokenText(raw));
    }
    return line;
  }

  // The last result's token for any result but a plain accepted read; null
  // when there is none to show.
  function acctPollRawToken(poll) {
    if (poll.applicability !== 'polled' || !poll.last_result) { return null; }
    var token = String(poll.last_result);
    return token === 'accepted' ? null : token;
  }

  function acctPollResultText(token) {
    if (!token) { return 'attempted'; }
    return Object.prototype.hasOwnProperty.call(ACCT_POLL_RESULT_WORDS, token)
      ? ACCT_POLL_RESULT_WORDS[token]
      : String(token);
  }

  // A poll whose last read brought the reading the row shows, with no
  // failing run: the windows say all the line would.
  function acctPollIsCalm(row) {
    var poll = row.poll;
    return poll.last_result === 'accepted' && !acctHasNumber(poll.failure_since_ms) &&
      !acctPollBroughtNoReading(row);
  }

  // A poll answered without a new reading when it was accepted (with or
  // without windows) yet the reading the row shows is older than the
  // attempt, or the row shows none. The reading shown is the newest window's
  // observation, or for a row reporting no windows, its last accepted
  // reading. A reading the poll itself brought is stamped after the attempt
  // began, so it is never older.
  function acctPollBroughtNoReading(row) {
    var result = row.poll.last_result;
    if (result !== 'accepted' && result !== 'no_windows') { return false; }
    var shown = acctShownReadingMs(row);
    return shown === null || shown < Number(row.poll.last_attempt_ms);
  }

  function acctShownReadingMs(row) {
    if (row.report === 'no_windows') {
      var last = row.last_accepted;
      return isPlainObject(last) && acctHasNumber(last.observed_at_ms) ? Number(last.observed_at_ms) : null;
    }
    var newest = null;
    row.windows.forEach(function (w) {
      if (acctHasNumber(w.observed_at_ms) && (newest === null || Number(w.observed_at_ms) > newest)) {
        newest = Number(w.observed_at_ms);
      }
    });
    return newest;
  }

  // The line's text, or null when the row draws no poll line.
  function acctPollText(row, nowMs) {
    var poll = row.poll;
    var token = poll.applicability;
    if (token === ACCT_POLL_UNREAD) { return null; }
    if (token !== 'polled') {
      return Object.prototype.hasOwnProperty.call(ACCT_POLL_WORDS, token)
        ? ACCT_POLL_WORDS[token]
        : 'usage poll ' + token;
    }
    var last = acctAgo(poll.last_attempt_ms, nowMs);
    if (last !== null && acctPollIsCalm(row)) { return null; }
    var parts = [];
    if (last === null) {
      parts.push('usage poll not attempted yet');
    } else if (acctPollBroughtNoReading(row)) {
      parts.push('usage poll answered ' + last + ', no new reading');
    } else {
      parts.push('usage poll ' + acctPollResultText(poll.last_result) + ' ' + last);
    }
    var failing = acctHasNumber(poll.failure_since_ms) && isFinite(nowMs)
      ? acctSpanText(Math.max(0, nowMs - Number(poll.failure_since_ms))) : null;
    if (failing !== null) { parts.push('failing for ' + failing); }
    if (acctHasNumber(poll.next_due_ms) && isFinite(nowMs)) {
      var due = Number(poll.next_due_ms) - nowMs;
      parts.push(due <= 0 ? 'due now' : 'next in ' + acctSpanText(due));
    }
    return parts.join(' - ');
  }

  // ---- shared --------------------------------------------------------------

  function acctHasNumber(v) {
    return v !== null && v !== undefined && isFinite(Number(v));
  }

  // "<span> ago" against the panel's clock, or null with no instant to read.
  function acctAgo(ms, nowMs) {
    if (!acctHasNumber(ms) || !isFinite(nowMs)) { return null; }
    return acctSpanText(Math.max(0, nowMs - Number(ms))) + ' ago';
  }

  // A coarse length of time, worded as the daemon words its causes: under a
  // minute, whole minutes, whole hours, then whole days.
  function acctSpanText(ms) {
    if (ms < ACCT_MINUTE_MS) { return 'under 1 min'; }
    if (ms < ACCT_HOUR_MS) { return Math.floor(ms / ACCT_MINUTE_MS) + ' min'; }
    if (ms < ACCT_DAY_MS) { return Math.floor(ms / ACCT_HOUR_MS) + ' h'; }
    return acctUnits(Math.floor(ms / ACCT_DAY_MS), ' day', ' days');
  }

  function acctText(tag, cls, value) {
    var node = document.createElement(tag);
    node.className = cls;
    node.textContent = (value === null || value === undefined) ? '' : String(value);
    return node;
  }
  // ---- end view:accounts -----------------------------------------------
