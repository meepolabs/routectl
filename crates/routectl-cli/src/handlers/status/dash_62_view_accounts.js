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

  var ACCT_MINUTE_MS = 60000;
  var ACCT_HOUR_MS = 3600000;
  var ACCT_DAY_MS = 86400000;

  // The usage poll's applicability, in words, for the states worth a line.
  // Every one is neutral: the needs-attention list, not this line, says
  // when a poll is a problem. An account the poll does not read draws no
  // line: its row already says it has no usage windows.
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
    wrap.appendChild(sectionHead('Background jobs', 'Since restart'));
    var list = document.createElement('div');
    list.className = 'card acct-drivers';
    list.appendChild(acctDriverBlock('refresh', 'Credential refresh', data.refresh_driver, false, nowMs));
    list.appendChild(acctDriverBlock('poll', 'Usage poll', data.poll_driver,
      data.poll_switched_off === true, nowMs));
    wrap.appendChild(list);
    return wrap;
  }

  // One job in the jobs card. A stopped driver reads amber: nothing keeps
  // its seats' logins or readings fresh while it is down. A running driver
  // whose job the config switches off does no work by choice, so it reads
  // off, neutrally, with no counts: its loop still counts sweeps that ask
  // nothing. One that is not running reads stopped, with its counts, whatever
  // the switch says, as the needs-attention list has it.
  var ACCT_DRIVER_WORDS = { running: 'Running', off: 'Off', stopped: 'Stopped' };

  function acctDriverBlock(key, name, driver, isSwitchedOff, nowMs) {
    var state = driver.running !== true ? 'stopped' : (isSwitchedOff ? 'off' : 'running');
    var cardEl = document.createElement('div');
    cardEl.id = 'accounts-driver-' + key;
    cardEl.className = 'acct-driver acct-driver--' + state;
    var head = document.createElement('div');
    head.className = 'acct-driver-head';
    head.appendChild(acctText('span', 'acct-driver-name', name));
    var said = acctText('span', 'acct-driver-state', null);
    said.appendChild(acctText('span', 'acct-state-dot', null));
    said.appendChild(document.createTextNode(ACCT_DRIVER_WORDS[state]));
    head.appendChild(said);
    cardEl.appendChild(head);
    if (state === 'off') { return cardEl; }
    var pairs = [['Last sweep', acctStamp(driver.last_sweep_ms, nowMs), acctSweepsText(driver.sweeps)]];
    if (driver.last_good_sweep_ms !== driver.last_sweep_ms) {
      pairs.push(['Last clean sweep', acctStamp(driver.last_good_sweep_ms, nowMs)]);
    }
    pairs.push(['Retryable failures', acctCountNode(driver.transient)]);
    pairs.push(['Permanent failures', acctCountNode(driver.definitive)]);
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
      cols: acctWindowColumns(rows.map(acctWindowsByKey)),
      nowMs: panelNowMs(rec),
      traffic: acctSeatTraffic(SOURCES[QUERY_SEATS_SOURCE]),
      places: acctPlacementIndex(rec.data.placement, rows),
      usablePools: poolsWithUsableLogin(rows)
    };
    var counts = acctPoolCounts(SOURCES.health);
    acctPoolNames(rows).forEach(function (pool) {
      var members = rows.filter(function (row) { return row.pools.indexOf(pool) >= 0; });
      wrap.appendChild(acctPoolGroup(pool, members, counts, ctx));
    });
    var loose = rows.filter(function (row) { return !row.pools.length; });
    if (loose.length) { wrap.appendChild(acctLooseGroup(loose, ctx)); }
    return wrap;
  }

  // Why an account shows twice, said only when one does.
  function acctPoolsHint(rows) {
    var shared = rows.some(function (row) { return Array.isArray(row.pools) && row.pools.length > 1; });
    return shared ? 'Listed under each of its pools' : null;
  }

  // The shape every row must have before any of it is drawn: a row missing
  // its key, its window list or its standing is a malformed payload.
  function acctCheckRow(row) {
    if (!isPlainObject(row) || typeof row.account !== 'string' ||
        typeof row.display_name !== 'string' || !Array.isArray(row.windows) ||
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
    if (!counts) { return 'Usable count not available'; }
    var p = counts[pool];
    if (!p) { return 'Usable count not reported'; }
    return acctCountText(p.eligible) + ' of ' + acctCountText(p.configured) + ' usable';
  }

  function acctPoolGroup(pool, members, counts, ctx) {
    var group = document.createElement('div');
    group.id = 'accounts-pool-' + idKey(pool);
    group.className = 'card acct-pool';
    group.appendChild(sectionHead(cfgName(pool), acctUsableText(pool, counts)));
    group.appendChild(acctTable(group.id, 'Seats in ' + pool, 'Seat', members, ctx, pool));
    return group;
  }

  // When no account here reports a window and some provider here has none
  // to report, the head says "no usage windows" once and each such account
  // shows a dash per window column; an account with a reason of its own (a
  // subscription login not read yet) still says it on its row.
  function acctLooseGroup(rows, ctx) {
    var group = document.createElement('div');
    group.id = 'accounts-nopool';
    group.className = 'card acct-pool';
    var saidInHead = rows.every(function (row) { return !row.windows.length; }) &&
      rows.some(function (row) { return acctNoWindowText(row) === ACCT_NO_WINDOWS; });
    group.appendChild(sectionHead('Not in a pool', saidInHead ? ACCT_NO_WINDOWS_HEAD : null));
    var loose = Object.create(ctx);
    loose.saidInHead = saidInHead;
    group.appendChild(acctTable(group.id, 'Accounts not in a pool', 'Account', rows, loose, null));
    return group;
  }

  var ACCT_NO_WINDOWS = 'no usage windows';
  var ACCT_NO_WINDOWS_HEAD = 'No usage windows';

  // ---- one table per pool --------------------------------------------------

  // One row per account and one column per usage window any account on the
  // view reports (ctx.cols), the same columns in every table; then the
  // traffic in the range. The columns' widths come from the colgroup, never
  // from what a cell holds, so a window's bars start and end at one x in
  // every table, whatever the seat names. Each account is its own tbody:
  // its row, then the lines only it carries (cause, fix, placement, poll),
  // each across the whole table.
  function acctTable(groupId, caption, seatHead, rows, ctx, pool) {
    var byKey = rows.map(acctWindowsByKey);
    var cols = ctx.cols;
    var t = document.createElement('table');
    t.id = groupId + '-table';
    t.className = 'acct-table';
    t.style.setProperty('--acct-win-cols', String(Math.max(cols.length, 1)));
    var cap = document.createElement('caption');
    cap.className = 'sr-only';
    cap.textContent = caption;
    t.appendChild(cap);
    t.appendChild(acctColumns(Math.max(cols.length, 1)));
    t.appendChild(acctTableHead(groupId, seatHead, cols));
    var span = 1 + Math.max(cols.length, 1) + ACCT_TRAFFIC_COLS;
    rows.forEach(function (row, i) {
      var id = pool === null
        ? 'accounts-row-' + idKey(row.account)
        : 'accounts-row-' + idKey(pool) + '-' + idKey(row.account);
      t.appendChild(acctSeat(row, byKey[i], cols, id, span, ctx, pool));
    });
    return tableScroll({ t: t, id: t.id, caption: caption });
  }

  var ACCT_TRAFFIC_COLS = 2;

  // The account column, the window columns, then requests and cost. Every
  // column but the account's has a set width, so the account column takes
  // what is left and a long name wraps inside it. The window count sets the
  // table's least width, past which it scrolls inside its card.
  function acctColumns(windowCols) {
    var group = document.createElement('colgroup');
    var classes = ['acct-col-seat'];
    for (var i = 0; i < windowCols; i++) { classes.push('acct-col-win'); }
    classes.push('acct-col-req', 'acct-col-cost');
    classes.forEach(function (cls) {
      var col = document.createElement('col');
      col.className = cls;
      group.appendChild(col);
    });
    return group;
  }

  // The head: the account, each window named by its length with "used",
  // said here once for every figure under it, then the traffic. A table
  // whose accounts report no window has one column for the words saying so.
  function acctTableHead(groupId, seatHead, cols) {
    var thead = document.createElement('thead');
    var tr = document.createElement('tr');
    tr.appendChild(acctHeadCell(seatHead, null));
    if (!cols.length) { tr.appendChild(acctHeadCell('Usage', null)); }
    cols.forEach(function (col) {
      tr.appendChild(acctHeadCell(acctColumnHead(col.sample), null));
    });
    tr.appendChild(acctHeadCell('Requests', 'num'));
    tr.appendChild(acctCostHead(groupId));
    thead.appendChild(tr);
    return thead;
  }

  // The cost head with its hint. The hint is hidden text in the cell, so
  // `abbr` keeps it out of what a screen reader repeats for each figure.
  function acctCostHead(groupId) {
    var th = acctHeadCell('', 'num');
    th.abbr = COST_LABEL;
    th.appendChild(hintLabel(groupId + '-cost-head', COST_LABEL, COST_METHOD));
    return th;
  }

  function acctHeadCell(text, cls) {
    var th = document.createElement('th');
    th.scope = 'col';
    if (cls) { th.className = cls; }
    th.textContent = text;
    return th;
  }

  // "5 h used", "7 days used - opus": the window's length, the word said
  // once for the column, then its vendor scope.
  function acctColumnHead(w) {
    var label = windowLengthText(Number(w.length_secs)) + ' used';
    return acctHasScope(w) ? label + ' - ' + w.scope : label;
  }

  function acctHasScope(w) {
    return w.scope !== null && w.scope !== undefined;
  }

  // One account's windows by their key, (length, scope). A window that is
  // not an object, has no numeric length or a scope that is not text, or
  // repeats a key the account already reported, has no one column to sit
  // in, so it is a malformed payload.
  function acctWindowsByKey(row) {
    var byKey = Object.create(null);
    row.windows.forEach(function (w) {
      if (!isPlainObject(w) || !isFiniteNumber(w.length_secs) ||
          (acctHasScope(w) && typeof w.scope !== 'string')) {
        throw new Error('accounts payload carries a malformed usage window');
      }
      var key = acctWindowKey(w);
      if (byKey[key]) { throw new Error('accounts payload reports one usage window twice'); }
      byKey[key] = w;
    });
    return byKey;
  }

  function acctWindowKey(w) {
    return String(w.length_secs) + ':' + (acctHasScope(w) ? w.scope : '');
  }

  // Every window key the accounts report, shortest first, an unscoped
  // window before the scoped ones of its length, scopes in text order.
  function acctWindowColumns(byKey) {
    var seen = Object.create(null);
    var cols = [];
    byKey.forEach(function (windows) {
      Object.keys(windows).forEach(function (key) {
        if (seen[key]) { return; }
        seen[key] = true;
        cols.push({ key: key, sample: windows[key] });
      });
    });
    return cols.sort(acctColumnOrder);
  }

  function acctColumnOrder(a, b) {
    var byLength = Number(a.sample.length_secs) - Number(b.sample.length_secs);
    if (byLength) { return byLength; }
    var sa = acctHasScope(a.sample) ? a.sample.scope : null;
    var sb = acctHasScope(b.sample) ? b.sample.scope : null;
    if (sa === sb) { return 0; }
    if (sa === null) { return -1; }
    if (sb === null) { return 1; }
    return sa < sb ? -1 : 1;
  }

  // ---- one account ---------------------------------------------------------

  // One account under `pool` (null for no pool), its own refresh unit: a
  // selection inside its fix holds this account alone while the rest of the
  // table keeps updating.
  function acctSeat(row, windows, cols, id, span, ctx, pool) {
    var cred = row.credential;
    var seat = markRefreshUnit(document.createElement('tbody'), id);
    seat.id = id;
    var kind = loginKind(cred.state, pool === null ? null : ctx.usablePools[pool] === true);
    seat.className = 'acct-seat acct-seat--' + kind;
    var tr = document.createElement('tr');
    tr.className = 'acct-seat-row';
    tr.appendChild(acctHead(row, kind));
    acctWindowCells(row, windows, cols, id, ctx).forEach(function (td) { tr.appendChild(td); });
    acctTrafficCells(row, ctx.traffic, id + '-traffic').forEach(function (td) { tr.appendChild(td); });
    seat.appendChild(tr);
    acctSeatLines(row, ctx).forEach(function (line) { seat.appendChild(acctLine(line, span)); });
    return seat;
  }

  // The lines under an account's row, each one thing: the cause and when it
  // began, the fix or the correction, the placement where the pool holds
  // the seat back, and the poll where it says something the windows do not.
  function acctSeatLines(row, ctx) {
    var cred = row.credential;
    var lines = [];
    var cause = acctCauseText(cred, ctx.nowMs);
    if (cause) { lines.push(acctText('div', 'acct-cause', cause)); }
    if (cred.fix) { lines.push(acctFix(cred.fix)); }
    if (cred.remediation) { lines.push(acctRemediation(cred.remediation)); }
    var placement = acctRowPlacement(row, ctx.places);
    if (placement) { lines.push(placement); }
    var poll = acctPollLine(row, ctx.nowMs);
    if (poll) { lines.push(poll); }
    return lines;
  }

  function acctLine(node, span) {
    var tr = document.createElement('tr');
    tr.className = 'acct-line';
    var td = document.createElement('td');
    td.colSpan = span;
    td.appendChild(node);
    tr.appendChild(td);
    return tr;
  }

  // An unusable seat is unranked for the reason its cause line already
  // gives, so it draws no placement line.
  function acctRowPlacement(row, places) {
    if (row.credential.state === 'unusable' || !places[row.account]) { return null; }
    return acctPlacement(places[row.account]);
  }

  // The characters a seat's entry name may break after.
  var SEAT_NAME_SEPARATORS = ['-', '_', '.'];

  // The most characters of a login label held to the entry's last
  // character; a label this short is held whole with its brackets.
  var SEAT_LABEL_GLUE = 4;

  // A seat's name in a narrow account column: the entry may break after
  // any of its separators, but its last piece and the label after it move
  // to a new line as one. The last piece starts after the last separator
  // with another character after it, so trailing separators stay with it,
  // and an entry with no such separator is all last piece. The label's
  // opening is held to the entry's last character and its close to its own
  // last character, so no line holds a label alone; a long label breaks
  // after its separators. The text is the name exactly, so a copy of it
  // reads as one: the daemon decides whether it ends in the label, and
  // `label` only says where the entry ends.
  function acctSeatName(displayName, label) {
    var close = label ? ' (' + label + ')' : '';
    var shown = close !== '' && displayName.slice(-close.length) === close;
    var whole = shown ? displayName.slice(0, -close.length) : displayName;
    var cut = seatNameCut(whole);
    var rest = whole.slice(cut);
    var name = cfgName('');
    if (cut > 0) { name.appendChild(seatNameHead(whole.slice(0, cut))); }
    var tail = acctText('span', 'acct-name-tail', null);
    if (rest.length > 1) { tail.appendChild(acctText('span', '', rest.slice(0, -1))); }
    appendSeatLabel(tail, rest.slice(-1), shown ? label : '');
    name.appendChild(tail);
    var node = document.createElement('span');
    node.className = 'acct-name';
    node.appendChild(name);
    return node;
  }

  function isSeatNameSeparator(ch) {
    return SEAT_NAME_SEPARATORS.indexOf(ch) >= 0;
  }

  // Where an entry's last piece starts: after its last separator that is
  // followed by a character other than a separator, or 0 when none is.
  function seatNameCut(entry) {
    for (var i = entry.length - 1; i > 0; i--) {
      if (isSeatNameSeparator(entry.charAt(i - 1)) && !isSeatNameSeparator(entry.charAt(i))) {
        return i;
      }
    }
    return 0;
  }

  // The pieces before the last, each free to end a line after its
  // separator.
  function seatNameHead(head) {
    var node = acctText('span', 'acct-name-head', null);
    appendSeparated(node, head);
    return node;
  }

  // `text` into `node`, a <wbr> after each separator: a hyphen offers that
  // break and an underscore or a dot does not, and a <wbr> adds no
  // character.
  function appendSeparated(node, text) {
    var piece = '';
    for (var i = 0; i < text.length; i++) {
      piece += text.charAt(i);
      if (isSeatNameSeparator(text.charAt(i))) {
        node.appendChild(document.createTextNode(piece));
        node.appendChild(document.createElement('wbr'));
        piece = '';
      }
    }
    if (piece) { node.appendChild(document.createTextNode(piece)); }
  }

  // The entry's last character and " (label)" after it: a short label is
  // held whole; a long one holds its opening to the entry and its last
  // character to the close, and breaks after its separators between, or
  // anywhere when a piece alone is wider than the column.
  function appendSeatLabel(tail, last, label) {
    var glue = seatLabelGlue(label);
    if (glue >= label.length) {
      tail.appendChild(acctText('span', 'acct-name-end', label ? last + ' (' + label + ')' : last));
      return;
    }
    tail.appendChild(acctText('span', 'acct-name-end', last + ' (' + label.slice(0, glue)));
    appendSeparated(tail, label.slice(glue, -1));
    tail.appendChild(acctText('span', 'acct-name-end', label.slice(-1) + ')'));
  }

  // How many leading characters of `label` are held to the entry: the whole
  // of a short label, else its first piece up to its first separator, at
  // most SEAT_LABEL_GLUE characters.
  function seatLabelGlue(label) {
    if (label.length <= SEAT_LABEL_GLUE) { return label.length; }
    for (var i = 1; i < SEAT_LABEL_GLUE; i++) {
      if (isSeatNameSeparator(label.charAt(i))) { return i; }
    }
    return SEAT_LABEL_GLUE;
  }

  // The account as the daemon names it, with its login state under it: a dot
  // in the state's color and the word. The account key other panels join on
  // rides in the title.
  function acctHead(row, kind) {
    var th = document.createElement('th');
    th.scope = 'row';
    th.className = 'acct-seat-head';
    var name = acctSeatName(row.display_name, row.login_label);
    name.title = row.account;
    th.appendChild(name);
    var login = document.createElement('span');
    login.className = 'acct-login acct-login--' + kind;
    login.appendChild(acctText('span', 'acct-state-dot', null));
    login.appendChild(document.createTextNode(acctLoginWord(row.credential.state, row.subscription === true)));
    th.appendChild(login);
    return th;
  }

  // The shared word; a state this build does not know is shown as sent.
  function acctLoginWord(state, isSubscription) {
    var word = loginWord(state, isSubscription);
    return word === null ? String(state) : word;
  }

  // The daemon's plain-words cause (a park's already says when it is tried
  // again), then when it began. The daemon sends no cause for an account
  // that was not loaded, so the line says where the cause is.
  function acctCauseText(cred, nowMs) {
    if (cred.state === 'not_built') {
      return 'not loaded at the last start or reload; routectl\'s log says why';
    }
    var parts = [];
    if (cred.cause) { parts.push(String(cred.cause)); }
    if (acctHasNumber(cred.since_ms)) { parts.push('since ' + clockText(Number(cred.since_ms), nowMs)); }
    return parts.join(' - ');
  }

  // The fix is the line to run, so it carries the row's emphasis and is a
  // copyable code element: Tab reaches it, and Ctrl+A then Ctrl+C copy it.
  function acctFix(fix) {
    var wrap = document.createElement('div');
    wrap.className = 'acct-fix';
    wrap.appendChild(acctText('span', 'acct-label', 'Fix'));
    wrap.appendChild(copyableCode('acct-fix-code', fix));
    return wrap;
  }

  // A correction no single command makes is an instruction in words, so it
  // is plain text, never a code element offered for copying.
  function acctRemediation(text) {
    var wrap = document.createElement('div');
    wrap.className = 'acct-fix acct-remediation';
    wrap.appendChild(acctText('span', 'acct-label', 'Fix'));
    wrap.appendChild(acctText('span', 'acct-remediation-text', String(text)));
    return wrap;
  }

  // ---- windows -------------------------------------------------------------

  // A cell per window column: the account's meter for that window, or a
  // dash that says the account reports no such window. An account with no
  // window at all says why in one cell across the window columns, never a
  // meter at zero, unless its section's head already says it: then a dash
  // per column.
  function acctWindowCells(row, windows, cols, rowId, ctx) {
    if (!row.windows.length) {
      var reason = acctNoWindowText(row);
      if (ctx.saidInHead && reason === ACCT_NO_WINDOWS) { return acctDashCells(cols.length); }
      var none = document.createElement('td');
      none.className = 'acct-nowin-cell';
      none.colSpan = Math.max(cols.length, 1);
      none.appendChild(acctText('span', 'acct-nowin', reason));
      return [none];
    }
    return cols.map(function (col) {
      var td = document.createElement('td');
      td.className = 'acct-win';
      var w = windows[col.key];
      td.appendChild(w
        ? acctWindow(w, rowId + '-win-' + idKey(col.key), ctx.nowMs)
        : acctNoWindow('no window of ' + windowLabel(col.sample)));
      return td;
    });
  }

  function acctDashCells(colCount) {
    var cells = [];
    for (var i = 0; i < Math.max(colCount, 1); i++) {
      var td = document.createElement('td');
      td.className = 'acct-win';
      td.appendChild(acctNoWindow(ACCT_NO_WINDOWS));
      cells.push(td);
    }
    return cells;
  }

  // A dash in a window column, spoken as what it means.
  function acctNoWindow(spoken) {
    var dash = document.createElement('span');
    dash.className = 'acct-win-none';
    var shown = acctText('span', 'acct-win-dash', '-');
    shown.setAttribute('aria-hidden', 'true');
    dash.appendChild(shown);
    dash.appendChild(srOnlyText(spoken));
    return dash;
  }

  function acctNoWindowText(row) {
    if (row.subscription !== true) { return ACCT_NO_WINDOWS; }
    if (row.report === 'no_windows') { return 'last reading had no usage windows'; }
    return NO_READING;
  }

  // The shared usage meter (usageMeter) in its column: the column head names
  // the window and says "used", so the meter's own label is only spoken.
  // For a fresh reading, how old it is and where it came from rides in the
  // tooltip and the spoken name; a stale one shows them on the line under
  // the reset instead, beside its mark.
  function acctWindow(w, id, nowMs) {
    var isStale = w.stale === true;
    return usageMeter({
      id: id,
      label: windowLabel(w),
      labelHidden: true,
      used: acctHasNumber(w.used) ? Number(w.used) : NaN,
      reset: acctResetText(w, nowMs),
      stale: isStale,
      reading: isStale ? null : acctReadingText(w),
      notes: acctWindowNotes(w)
    });
  }

  function acctUnits(n, one, many) { return n + (n === 1 ? one : many); }

  // The notes a reading needs a word for: a stale one shows its age and
  // source with the stale mark, and a window kept from an earlier report
  // says so. Empty for a fresh reading.
  function acctWindowNotes(w) {
    var notes = [];
    if (w.stale === true) {
      notes.push(acctText('span', 'acct-win-read', acctReadingText(w)));
      notes.push(acctText('span', 'acct-stale', 'Stale'));
    }
    if (w.kept === true) { notes.push(acctText('span', 'acct-kept', 'From an earlier report')); }
    return notes;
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
  // `isUnread` marks a seat the meter holds nothing for: a ranking also says
  // `no_reading` of a seat whose windows do not cover the ranked model.
  function acctPlacementIndex(placement, rows) {
    var byAccount = Object.create(null);
    var unread = Object.create(null);
    rows.forEach(function (row) { unread[row.account] = row.report === 'no_reading'; });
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
        list.push({ ranking: entry, seat: seat, isUnread: unread[seat.account] === true });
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
    wrap.appendChild(acctText('span', 'acct-label', 'Placement'));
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

  function acctReasonText(token, isUnread) {
    if (token === 'no_reading' && isUnread) { return NO_READING; }
    return Object.prototype.hasOwnProperty.call(ACCT_REASON_WORDS, token) ? ACCT_REASON_WORDS[token] : token;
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
    var reason = acctText('span', 'acct-place-reason', acctReasonText(token, place.isUnread));
    reason.title = token;
    line.appendChild(reason);
    return line;
  }

  // ---- traffic in the selected range --------------------------------------

  // The seat-grouped answer as metrics by exact account key, or the reason
  // there is none. A group whose account is null (the unattributed rows) or
  // names no configured account (a retired login) has no row to land on.
  // Guarded as acctPoolCounts guards health: an answer that is not current,
  // or not grouped by seat, costs the traffic cells alone. `stale` is the
  // words for figures that are kept and not current, null for current ones;
  // `isStaleSaid` is whether the view's status line says the same already.
  function acctSeatTraffic(rec) {
    if (rec.state === 'loading') { return acctNoTraffic('Loading'); }
    var view = queryViewOf(rec.name);
    if (!view) { return acctNoTraffic('not available'); }
    try {
      var byAccount = Object.create(null);
      rec.data.groups.forEach(function (g, i) {
        if (!Object.prototype.hasOwnProperty.call(g, 'account')) {
          throw new Error('query payload is not grouped by seat');
        }
        if (typeof g.account === 'string') { byAccount[g.account] = view.groups[i].metrics; }
      });
      markRenderAttempt(rec.name);
      return {
        note: null,
        byAccount: byAccount,
        stale: rec.state === 'stale' ? notCurrentText('stale', rec.liveAt) : null,
        isStaleSaid: saidOnStatusLine(rec)
      };
    } catch (e) {
      recordRenderFault(rec.name);
      return acctNoTraffic('not available');
    }
  }

  function acctNoTraffic(note) {
    return { note: note, byAccount: null, stale: null, isStaleSaid: false };
  }

  // The account's requests and cost in the range, each in its own
  // right-aligned column; with no group in range, one cell across both
  // says why in words, never a zero. Cells that are not current say since
  // when in their tooltip, and the first one in hidden text, once a row.
  function acctTrafficCells(row, traffic, id) {
    var m = traffic.byAccount ? traffic.byAccount[row.account] : null;
    var first = acctTrafficCell(id, 'acct-traffic', traffic);
    var cells = [first];
    if (!m) {
      first.colSpan = ACCT_TRAFFIC_COLS;
      first.appendChild(acctText('span', 'acct-traffic-note', traffic.note || acctNoTrafficText()));
    } else {
      var count = acctText('span', 'acct-traffic-req', null);
      count.appendChild(figure(humanCount(m.requests), null, null));
      first.appendChild(count);
      var cost = acctTrafficCell(id + '-cost', 'acct-cost', traffic);
      cost.appendChild(acctCostNode(m));
      cells.push(cost);
    }
    if (traffic.stale && !traffic.isStaleSaid) { first.appendChild(srOnlyText(' - ' + traffic.stale)); }
    return cells;
  }

  function acctTrafficCell(id, cls, traffic) {
    var cell = document.createElement('td');
    cell.id = id;
    cell.className = 'num ' + cls;
    if (traffic.stale) {
      cell.classList.add('acct-traffic--stale');
      cell.title = traffic.stale;
    }
    return cell;
  }

  // A configured account with no seat group carried nothing in the range,
  // which is said in words, never as a zero count.
  function acctNoTrafficText() {
    var through = selectedProvider ? ' through ' + selectedProvider : '';
    return 'no traffic' + through + ' ' + WINDOW_SPAN[selectedWindow];
  }

  // The account's estimated cost, the one figure every view draws, over the
  // note on prices it is missing.
  function acctCostNode(m) {
    var cost = document.createElement('span');
    cost.className = 'acct-traffic-cost';
    cost.appendChild(estimatedCostFigure(m));
    var missing = pricesMissingNote(m);
    if (missing) { cost.appendChild(missing); }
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
