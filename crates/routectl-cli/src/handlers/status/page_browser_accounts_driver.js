// ---- scenarios: the Accounts view -----------------------------------------
//
// Test-only snippet injected after page_browser_driver.js. The accounts
// panel arrives in the /status aggregate; each scenario rewrites that panel
// per answer (n = answers for /status before this one) and reads the rows
// the page drew from it. Ids are the page's own: `accounts-row-` plus the
// encoded pool and account keys is an account's tbody in its pool's table,
// and that id plus `-traffic` its requests cell.
(function (d) {
  'use strict';

  var BODY = 'body-accounts';
  var SEAT_ROW = 'accounts-row-kseats-kanthropic_23_a';
  var SEAT_ROW_IN_BACKUP = 'accounts-row-kbackup-kanthropic_23_a';
  var CODEX_ROW = 'accounts-row-kseats-kcodex';
  var API_KEY_ROW = 'accounts-row-k_23_anthropic';
  var CLOUD_ROW = 'accounts-row-k_23_bed';
  var COMPAT_ROW = 'accounts-row-k_23_compat';
  var POLLED_WINDOW = SEAT_ROW + '-win-k18000_3a_';
  var STALE_WINDOW = SEAT_ROW + '-win-k604800_3a_opus';

  function byId(id) {
    var node = document.getElementById(id);
    if (!node) { throw new Error('no #' + id); }
    return node;
  }

  function textIn(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  function texts(root, selector) {
    return Array.prototype.map.call(root.querySelectorAll(selector), function (n) {
      return n.textContent;
    });
  }

  function rewriteAccounts(edit) {
    d.rewrite(function (url, text, n) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      edit(agg.panels.accounts.data, n);
      return JSON.stringify(agg);
    });
  }

  function row(data, account) {
    var found = data.accounts.filter(function (r) { return r.account === account; })[0];
    if (!found) { throw new Error('no fixture row ' + account); }
    return found;
  }

  function settled() {
    return d.waitUntil('the accounts rows', function () {
      return document.getElementById(SEAT_ROW);
    });
  }

  function color(node, prop) {
    return getComputedStyle(node)[prop];
  }

  // ---- what each row says -------------------------------------------------

  d.scenario('accounts-rows', function () {
    rewriteAccounts(function (data) {
      row(data, '#compat').poll.applicability = 'off';
      row(data, '#bed').poll.applicability = 'not_yet_named';
    });
    return settled().then(function () {
      var body = byId(BODY);
      var seat = byId(SEAT_ROW);
      var fix = seat.querySelector('.acct-fix-code');
      return {
        pools: texts(body, '.acct-pool > .card-head .card-title'),
        pool_hints: texts(body, '.acct-pool > .card-head .card-hint'),
        names: texts(body, '.acct-name'),
        seat_in_both_pools: !!document.getElementById(SEAT_ROW_IN_BACKUP),
        seat_login: textIn(seat, '.acct-login'),
        seat_login_class: seat.querySelector('.acct-login').className,
        seat_row_class: seat.className,
        api_key_login_class: byId(API_KEY_ROW).querySelector('.acct-login').className,
        compat_login_class: byId(COMPAT_ROW).querySelector('.acct-login').className,
        seat_cause: textIn(seat, '.acct-cause'),
        seat_fix: fix ? { tag: fix.tagName.toLowerCase(), tab_index: fix.tabIndex, text: fix.textContent } : null,
        seat_poll: seat.querySelector('.acct-poll') ? d.shownText(seat.querySelector('.acct-poll')) : null,
        pools_hint: textIn(body, '[data-unit="accounts-pools"] > .card-head .card-hint'),
        codex_login: textIn(byId(CODEX_ROW), '.acct-login'),
        codex_cause: textIn(byId(CODEX_ROW), '.acct-cause'),
        api_key_login: textIn(byId(API_KEY_ROW), '.acct-login'),
        cloud_cause: textIn(byId(CLOUD_ROW), '.acct-cause'),
        compat_poll: textIn(byId(COMPAT_ROW), '.acct-poll'),
        compat_cause: textIn(byId(COMPAT_ROW), '.acct-cause'),
        compat_fix_codes: byId(COMPAT_ROW).querySelectorAll('.acct-fix-code').length,
        compat_codes: byId(COMPAT_ROW).querySelectorAll('code').length,
        compat_remediation: textIn(byId(COMPAT_ROW), '.acct-remediation-text'),
        seat_remediation: textIn(seat, '.acct-remediation-text'),
        cloud_poll: textIn(byId(CLOUD_ROW), '.acct-poll'),
        poll_colors: [COMPAT_ROW, CLOUD_ROW].map(function (id) {
          return color(byId(id).querySelector('.acct-poll'), 'color');
        }),
        api_key_poll: textIn(byId(API_KEY_ROW), '.acct-poll'),
        error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length
      };
    });
  });

  // ---- the accounts in no pool -------------------------------------------

  // What the "Not in a pool" table says about usage windows: its head's
  // hint, and per account its window cells (a dash with its spoken words,
  // or the row's own words). With `codexLoose`, Codex (a subscription login
  // whose reading had no windows) is moved out of its pool too.
  function looseSeen() {
    var group = byId('accounts-nopool');
    var heads = group.querySelectorAll('thead th');
    return {
      hint: textIn(group, ':scope > .card-head .card-hint'),
      heads: Array.prototype.map.call(heads, function (th) { return th.textContent; }),
      rows: Array.prototype.map.call(group.querySelectorAll('.acct-seat'), function (seat) {
        return {
          name: textIn(seat, '.acct-name'),
          words: textIn(seat, '.acct-nowin'),
          cells: Array.prototype.map.call(seat.querySelectorAll('td.acct-win'), function (td) {
            var none = td.querySelector('.acct-win-none');
            return { shown: none ? d.shownText(none) : null, spoken: none ? d.accessibleName(none) : null };
          })
        };
      })
    };
  }

  d.scenario('accounts-loose', function () {
    var codexLoose = !!window.routectlCodexLoose;
    rewriteAccounts(function (data) {
      if (codexLoose) { row(data, 'codex').pools = []; }
    });
    return settled().then(function () {
      return d.waitUntil('the accounts in no pool', function () {
        return !codexLoose || !!document.getElementById('accounts-row-kcodex');
      });
    }).then(looseSeen);
  });

  // The raw token of a row's poll line, as an operator reaches it: the
  // line's title, and the visually hidden text a screen reader hears. Null
  // when the line carries none.
  function pollRaw(line) {
    if (!line || !line.title) { return null; }
    var hidden = line.querySelectorAll('.raw-token');
    return {
      text: line.title,
      hidden: Array.prototype.map.call(hidden, function (n) { return n.textContent; }),
      name: d.accessibleName(line)
    };
  }

  // A row's poll line, its shown text, its raw token; null when the row
  // draws no poll line.
  function pollSeen(id) {
    var line = byId(id).querySelector('.acct-poll');
    if (!line) { return null; }
    return { text: d.shownText(line), raw: pollRaw(line) };
  }

  // The seat's last poll as served (a timeout), and Codex polled with a
  // result token this build does not know.
  d.scenario('accounts-poll-result', function () {
    rewriteAccounts(function (data) {
      var codex = row(data, 'codex').poll;
      codex.applicability = 'polled';
      codex.last_result = 'not_yet_named';
      codex.last_attempt_ms = row(data, 'anthropic#a').poll.last_attempt_ms;
    });
    return settled().then(function () {
      return { seat: pollSeen(SEAT_ROW), codex: pollSeen(CODEX_ROW) };
    });
  });

  // The seat's poll accepted 30 s ago and its newest window read by that
  // same poll: a healthy read.
  d.scenario('accounts-poll-healthy', function () {
    rewriteAccounts(function (data) {
      var seat = row(data, 'anthropic#a');
      var polledAt = seat.windows[0].observed_at_ms + 30000;
      seat.windows[0].observed_at_ms = polledAt;
      seat.poll.last_result = 'accepted';
      seat.poll.last_attempt_ms = polledAt;
      seat.poll.failure_since_ms = null;
    });
    return settled().then(function () { return { seat: pollSeen(SEAT_ROW) }; });
  });

  // Polls that answered 30 s ago without changing what the row shows: the
  // seat accepted while its newest window stays 1 min old, and Codex, which
  // shows no reading, answered with no windows.
  d.scenario('accounts-poll-no-new-reading', function () {
    rewriteAccounts(function (data) {
      var seat = row(data, 'anthropic#a');
      var attemptAt = seat.windows[0].observed_at_ms + 30000;
      seat.poll.last_result = 'accepted';
      seat.poll.last_attempt_ms = attemptAt;
      seat.poll.failure_since_ms = null;
      var codex = row(data, 'codex');
      codex.poll.applicability = 'polled';
      codex.poll.last_result = 'no_windows';
      codex.poll.last_attempt_ms = attemptAt;
      codex.poll.next_due_ms = null;
    });
    return settled().then(function () {
      return { seat: pollSeen(SEAT_ROW), codex: pollSeen(CODEX_ROW) };
    });
  });

  // Ctrl+A pressed on the logged-out seat's focused fix command, and on the
  // focused pane itself, which carries no command.
  d.scenario('accounts-fix-select-all', function () {
    return settled().then(function () {
      var fix = byId(SEAT_ROW).querySelector('.acct-fix-code');
      return {
        fix_text: fix.textContent,
        fix: d.pressSelectAll(fix),
        pane: d.pressSelectAll(byId('pane-accounts')),
        user_select: getComputedStyle(fix).userSelect
      };
    });
  });

  // ---- a row is kept across a refresh ------------------------------------

  d.scenario('accounts-row-kept', function () {
    rewriteAccounts(function (data, n) {
      row(data, 'anthropic#a').windows[0].used = 0.42 + n / 100;
    });
    return settled().then(function () {
      var kept = byId(SEAT_ROW);
      var fill = byId(POLLED_WINDOW).querySelector('.meter-fill');
      return d.acrossRounds('/status', 2, function () {
        return {
          same_node: document.getElementById(SEAT_ROW) === kept,
          same_meter: byId(POLLED_WINDOW).querySelector('.meter-fill') === fill,
          connected: kept.isConnected,
          figure: textIn(byId(POLLED_WINDOW), '.meter-pct')
        };
      });
    });
  });

  // ---- windows by length, level and age ----------------------------------

  function window_(length, used, extra) {
    var w = {
      class: length <= 86400 ? 'short' : 'long',
      length_secs: length,
      scope: null,
      used: used,
      remaining: 1 - used,
      reset_at_ms: null,
      started: 'yes',
      source: 'poll',
      observed_at_ms: 0,
      age_ms: 60000,
      stale: false
    };
    Object.keys(extra || {}).forEach(function (k) { w[k] = extra[k]; });
    return w;
  }

  function windowSeen(id) {
    var node = byId(id);
    var fill = node.querySelector('.meter-fill');
    return {
      label: textIn(node, '.meter-label'),
      used: textIn(node, '.meter-pct'),
      shown: d.shownText(node),
      reset: textIn(node, '.meter-reset'),
      title: node.title,
      name: d.accessibleName(node),
      level: textIn(node, '.meter-word'),
      meta: d.shownText(node.querySelector('.meter-notes')),
      stale_mark: textIn(node, '.acct-stale'),
      opacity: color(node, 'opacity'),
      fill: fill ? color(fill, 'backgroundColor') : null,
      fill_opacity: fill ? color(fill, 'opacity') : null,
      used_color: color(node.querySelector('.meter-pct'), 'color'),
      label_color: color(node.querySelector('.meter-label'), 'color')
    };
  }

  // The Codex login reports three windows: the 18000 s one that Codex calls
  // its primary, a 7 day one nearly used and a 30 day one at its limit.
  d.scenario('accounts-windows', function () {
    rewriteAccounts(function (data) {
      var codex = row(data, 'codex');
      codex.report = 'windows';
      codex.windows = [
        window_(18000, 0.5),
        window_(604800, 0.95),
        window_(2592000, 1)
      ];
      row(data, 'anthropic#a').windows[1].age_ms = 3 * 3600000;
    });
    return settled().then(function () {
      var codex = byId(CODEX_ROW);
      return {
        codex_text: codex.textContent,
        five_hour: windowSeen(CODEX_ROW + '-win-k18000_3a_'),
        week: windowSeen(CODEX_ROW + '-win-k604800_3a_'),
        month: windowSeen(CODEX_ROW + '-win-k2592000_3a_'),
        polled: windowSeen(POLLED_WINDOW),
        stale: windowSeen(STALE_WINDOW)
      };
    });
  });

  // ---- when each window resets -------------------------------------------

  // The Codex login reports four windows against the panel's clock: one
  // resetting in 4 h 10 min, one in 5 days 20 h, one 8 days out and one
  // not started (with the provisional reset an unstarted window carries).
  // The labeled seat's 5 h window resets one minute before the panel's
  // clock.
  d.scenario('accounts-resets', function () {
    var served = {};
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var now = Date.parse(agg.panels.accounts.as_of);
      served.as_of_ms = now;
      var data = agg.panels.accounts.data;
      var codex = row(data, 'codex');
      codex.report = 'windows';
      codex.windows = [
        window_(18000, 0.3, { reset_at_ms: now + 250 * 60000 }),
        window_(604800, 0.2, { reset_at_ms: now + (5 * 24 + 20) * 3600000 }),
        window_(2592000, 0.1, { reset_at_ms: now + 8 * 24 * 3600000 }),
        window_(86400, 0, { started: 'no', reset_at_ms: now + 24 * 3600000 })
      ];
      var seat = row(data, 'anthropic#a');
      seat.windows[0].reset_at_ms = now - 60000;
      seat.windows[1].age_ms = 3 * 3600000;
      return JSON.stringify(agg);
    });
    return settled().then(function () {
      return {
        as_of_ms: served.as_of_ms,
        soon: windowSeen(CODEX_ROW + '-win-k18000_3a_'),
        days: windowSeen(CODEX_ROW + '-win-k604800_3a_'),
        dated: windowSeen(CODEX_ROW + '-win-k2592000_3a_'),
        unstarted: windowSeen(CODEX_ROW + '-win-k86400_3a_'),
        passed: windowSeen(POLLED_WINDOW),
        stale: windowSeen(STALE_WINDOW)
      };
    });
  });

  // ---- traffic in the selected range -------------------------------------

  var SEAT_TRAFFIC = SEAT_ROW + '-traffic';
  var CODEX_TRAFFIC = CODEX_ROW + '-traffic';

  // The seat-grouped QUERY answers as the page receives them, newest last.
  var seatAnswers = [];

  function isSeatAnswer(data) {
    return !!data && Array.isArray(data.groups) &&
      data.groups.some(function (g) { return Object.prototype.hasOwnProperty.call(g, 'account'); });
  }

  function rewriteSeatAnswers(edit) {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var env = JSON.parse(text);
      if (!isSeatAnswer(env.data)) { return text; }
      if (edit) { edit(env.data); }
      seatAnswers.push(env.data);
      return JSON.stringify(env);
    });
  }

  function group(data, account) {
    var found = data.groups.filter(function (g) { return g.account === account; })[0];
    if (!found) { throw new Error('no seat group ' + account); }
    return found;
  }

  function seatGroup(data, account, metrics) {
    var copy = JSON.parse(JSON.stringify(group(data, 'anthropic#a').metrics));
    Object.keys(metrics).forEach(function (k) { copy[k] = metrics[k]; });
    return { label: account, account: account, provider_entry: null, login_label: null, display_name: null,
      metrics: copy };
  }

  // What one estimated-cost figure shows and says (see the tiles driver).
  function costFigureSeen(fig) {
    if (!fig) { return null; }
    return {
      shown: d.shownText(fig),
      faint: fig.classList.contains('mag-zero'),
      title: fig.title || null,
      name: d.accessibleName(fig)
    };
  }

  // An account's traffic cells: the requests cell named `id`, and the cost
  // cell beside it when there is a count.
  function trafficSeen(id) {
    var row = byId(id).closest('tr');
    var cells = row.querySelectorAll('td.acct-traffic, td.acct-cost');
    return {
      text: Array.prototype.map.call(cells, function (c) { return d.shownText(c); }).join(' | '),
      req: textIn(row, '.acct-traffic-req'),
      cost: costFigureSeen(row.querySelector('.acct-traffic-cost .cost-fig')),
      cost_cell_name: d.accessibleName(row.querySelector('td.acct-cost')),
      note: textIn(row, '.acct-traffic-note')
    };
  }

  function trafficSettled(id) {
    return d.waitUntil('the traffic line of #' + id, function () {
      var line = document.getElementById(id);
      return line && line.querySelector('.acct-traffic-req');
    });
  }

  function lastSeatAnswer() {
    return seatAnswers[seatAnswers.length - 1];
  }

  function requestsOf(data, account) {
    var g = data.groups.filter(function (x) { return x.account === account; })[0];
    return g ? g.metrics.requests : null;
  }

  function setMetrics(data, account, metrics) {
    var m = group(data, account).metrics;
    Object.keys(metrics).forEach(function (k) { m[k] = metrics[k]; });
  }

  // The seat answer gains a decoy group keyed `CODEX` (configured: `codex`);
  // the served API-key and compat groups are priced configured-credential
  // traffic and the labeled seat's is a managed login's. The retired login's
  // group stays as served.
  d.scenario('accounts-traffic', function () {
    rewriteSeatAnswers(function (data) {
      setMetrics(data, 'anthropic#a', {
        credential_sources: { managed_login: { requests: 1, estimated_cost_usd: 1.234 } }
      });
      data.groups.push(seatGroup(data, 'CODEX', { requests: 777 }));
      setMetrics(data, '#anthropic', {
        credential_sources: { configured_credential: { requests: 1, estimated_cost_usd: 0.5 } }
      });
      setMetrics(data, '#compat', {
        credential_sources: { configured_credential: { requests: 1, estimated_cost_usd: 0.25 } }
      });
    });
    return trafficSettled(SEAT_TRAFFIC).then(function () {
      var answer = lastSeatAnswer();
      var body = byId(BODY);
      return {
        answered_accounts: answer.groups.map(function (g) { return g.account; }),
        answered_seat_requests: requestsOf(answer, 'anthropic#a'),
        answered_decoy_requests: requestsOf(answer, 'CODEX'),
        row_accounts: Array.prototype.map.call(body.querySelectorAll('.acct-name'), function (n) {
          return n.title;
        }),
        traffic_lines: body.querySelectorAll('.acct-traffic').length,
        seat: trafficSeen(SEAT_TRAFFIC),
        seat_in_backup: trafficSeen(SEAT_ROW_IN_BACKUP + '-traffic'),
        codex: trafficSeen(CODEX_TRAFFIC),
        api_key: trafficSeen(API_KEY_ROW + '-traffic'),
        compat: trafficSeen(COMPAT_ROW + '-traffic'),
        cloud: trafficSeen(CLOUD_ROW + '-traffic'),
        range_head: document.getElementById('accounts-traffic-range')
      };
    });
  });

  // One answer per row of `window.routectlCostRows` ([{name, metrics}]): the
  // row's cost fields on the labeled seat's group. Every row is read off
  // the seat's traffic line once its answer lands, with the name of its
  // column and the earlier cost marks anywhere on the view.
  d.scenario('accounts-traffic-cost-rows', function () {
    var rows = window.routectlCostRows;
    var served = 0;
    rewriteSeatAnswers(function (data) {
      setMetrics(data, 'anthropic#a', rows[Math.min(served, rows.length - 1)].metrics);
      served += 1;
    });
    var out = [];
    var step = trafficSettled(SEAT_TRAFFIC);
    rows.forEach(function (_, i) {
      step = step.then(function () {
        return d.waitUntil('the seat answer for row ' + i, function () { return served > i; });
      }).then(function () {
        return d.sleep(200);
      }).then(function () {
        var body = byId(BODY);
        var head = byId(SEAT_TRAFFIC).closest('table').querySelector('thead th:last-child');
        out.push({
          seat: trafficSeen(SEAT_TRAFFIC),
          label: d.metricLabel(head, head),
          old_marks: d.oldCostMarks(body)
        });
      });
    });
    return step.then(function () { return out; });
  });

  // The seat answer as the endpoint serves it, less the compat entry's
  // group: the API-key entry's own group lands on its row, and an API-key
  // entry and a cloud entry with no group in range are idle.
  d.scenario('accounts-traffic-entry', function () {
    var served = null;
    rewriteSeatAnswers(function (data) {
      if (!served) { served = data.groups.map(function (g) { return g.account; }); }
      data.groups = data.groups.filter(function (g) { return g.account !== '#compat'; });
    });
    return trafficSettled(API_KEY_ROW + '-traffic').then(function () {
      var answer = lastSeatAnswer();
      return {
        served_accounts: served,
        answered_api_key_requests: requestsOf(answer, '#anthropic'),
        api_key: trafficSeen(API_KEY_ROW + '-traffic'),
        compat: trafficSeen(COMPAT_ROW + '-traffic'),
        cloud: trafficSeen(CLOUD_ROW + '-traffic'),
        page_text: byId(BODY).textContent
      };
    });
  });

  // The seat answer arrives with its groups stripped of their account
  // identity, as a model or provider grouping is: nothing in it can be joined
  // to an account.
  d.scenario('accounts-traffic-not-seat', function () {
    rewriteSeatAnswers(function (data) {
      data.groups.forEach(function (g) {
        delete g.account;
        delete g.provider_entry;
        delete g.login_label;
        delete g.display_name;
      });
    });
    return d.waitUntil('the seat answer', function () { return seatAnswers.length > 0; })
      .then(function () {
        return d.waitUntil('a traffic note', function () {
          var line = document.getElementById(SEAT_TRAFFIC);
          return line && textIn(line, '.acct-traffic-note') !== 'Loading';
        });
      })
      .then(function () {
        var body = byId(BODY);
        return {
          seat: trafficSeen(SEAT_TRAFFIC),
          codex: trafficSeen(CODEX_TRAFFIC),
          rows: body.querySelectorAll('.acct-seat').length,
          error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length
        };
      });
  });

  // Opened with a provider scope in the address: the seat QUERY carries it,
  // and the view says so beside a control that lifts it.
  d.scenario('accounts-traffic-scoped', function () {
    rewriteSeatAnswers(null);
    return trafficSettled(SEAT_TRAFFIC).then(function () {
      var reset = document.getElementById('accounts-scope-reset');
      var strip = reset ? reset.closest('.card-head') : null;
      return {
        head: document.getElementById('accounts-traffic-range'),
        scope_title: strip ? textIn(strip, '.card-title') : null,
        scope_hint: strip ? textIn(strip, '.card-hint') : null,
        codex_note: textIn(byId(CODEX_ROW), '.acct-traffic-note'),
        reset: reset ? reset.textContent : null,
        rows: byId(BODY).querySelectorAll('.acct-seat').length
      };
    });
  });

  // ---- the range moves the traffic lines and nothing else ----------------

  function isWeekQuery(init) {
    if (!init || init.method !== 'QUERY' || typeof init.body !== 'string') { return false; }
    return JSON.parse(init.body).window === 'week';
  }

  // Everything an account shows but its traffic cells.
  function rowState() {
    var rows = Array.prototype.map.call(byId(BODY).querySelectorAll('.acct-seat'), function (rowEl) {
      var parts = Array.prototype.filter.call(rowEl.querySelectorAll('tr > *'), function (cell) {
        return !cell.classList.contains('acct-traffic') && !cell.classList.contains('acct-cost');
      });
      return {
        id: rowEl.id,
        text: parts.map(function (p) { return p.textContent; }).join(' | ')
      };
    });
    return { rows: rows };
  }

  function rangeSeen() {
    var pools = document.querySelector('#body-accounts [data-source="accounts"]');
    return {
      head: document.getElementById('accounts-traffic-range'),
      covers: byId('window-covers').textContent,
      covers_hidden: byId('window-covers').hidden,
      windowless: byId('range-trigger').getAttribute('data-windowless'),
      week_pressed: d.rangeButton('week').getAttribute('aria-pressed'),
      seat: trafficSeen(SEAT_TRAFFIC),
      codex: trafficSeen(CODEX_TRAFFIC),
      pools_pending: pools.classList.contains('section--pending'),
      pools_skeleton: !!pools.querySelector('.skeleton'),
      seat_row_kept: document.getElementById(SEAT_ROW) === keptRow,
      window_kept: document.getElementById(POLLED_WINDOW) === keptWindow,
      rows: rowState().rows
    };
  }

  var keptRow = null;
  var keptWindow = null;

  // Today's traffic, then Week with its seat answer held: the lines say they
  // are loading under the new heading while every login, window and poll
  // line stays as it was, in the same nodes; then Week's answer lands.
  d.scenario('accounts-traffic-range', function () {
    rewriteSeatAnswers(null);
    d.hold(function (url, init) { return isWeekQuery(init) ? 1500 : 0; });
    var out = {};
    return trafficSettled(SEAT_TRAFFIC).then(function () {
      keptRow = byId(SEAT_ROW);
      keptWindow = byId(POLLED_WINDOW);
      out.today = rangeSeen();
      out.today_requests = requestsOf(lastSeatAnswer(), 'anthropic#a');
      out.answers_at_click = seatAnswers.length;
      d.pickWindow('week');
      return d.sleep(200);
    }).then(function () {
      out.held = rangeSeen();
      return d.waitUntil('the week seat answer', function () {
        return seatAnswers.length > out.answers_at_click;
      });
    }).then(function () {
      return trafficSettled(SEAT_TRAFFIC);
    }).then(function () {
      out.week = rangeSeen();
      out.week_requests = requestsOf(lastSeatAnswer(), 'anthropic#a');
      return out;
    });
  });

  // ---- placement rank and kept windows ------------------------------------

  function placeSeen(id) {
    var node = byId(id);
    return {
      entries: texts(node, '.acct-place-entry'),
      titles: Array.prototype.map.call(node.querySelectorAll('.acct-place-reason'), function (n) {
        return n.title;
      })
    };
  }

  // The seat's login served usable, so its placement is the only reason
  // line the row carries.
  function usableLogin(data, account) {
    row(data, account).credential = {
      state: 'usable', cause: null, since_ms: null, until_ms: null, fix: null, remediation: null
    };
  }

  // The fixture ranks the labeled seat in one pool for two models: first,
  // then unavailable. This adds the Codex login second to the first ranking
  // with a reason this build has no words for, and a third ranking whose
  // seats are a key that differs from the labeled seat's only in case (held
  // back, so a join on it would draw a line), the labeled seat's provider
  // entry name and a member that forwards the client's credential: none of
  // them a configured account. The labeled seat's 5 h window is kept and
  // stale at once.
  d.scenario('accounts-placement', function () {
    rewriteAccounts(function (data) {
      usableLogin(data, 'anthropic#a');
      var pools = data.placement.pools;
      pools[1].seats.push(
        { account: 'codex', rank: 2, tier: 'roomy', score: 2.5, reason: 'not_yet_named' }
      );
      pools.push({
        pool: 'claude-pool',
        model: 'claude-haiku-4-5',
        seats: [
          { account: 'ANTHROPIC#a', rank: 3, tier: 'low_room', score: 0.05, reason: 'low_room' },
          { account: 'claude-seat', rank: 1, tier: 'roomy', score: 0.9, reason: 'pace' },
          { account: null, rank: 2, tier: 'roomy', score: 0.7, reason: 'pace' }
        ]
      });
      var keptWindow = row(data, 'anthropic#a').windows[0];
      keptWindow.kept = true;
      keptWindow.stale = true;
      keptWindow.remaining = null;
    });
    return settled().then(function () {
      var kept = byId(POLLED_WINDOW);
      var plain = byId(STALE_WINDOW);
      var keptMark = kept.querySelector('.acct-kept');
      return {
        seat: placeSeen(SEAT_ROW),
        seat_in_backup: placeSeen(SEAT_ROW_IN_BACKUP),
        codex: placeSeen(CODEX_ROW),
        api_key_places: byId(API_KEY_ROW).querySelectorAll('.acct-place').length,
        api_key_text: byId(API_KEY_ROW).textContent,
        kept: {
          mark: textIn(kept, '.acct-kept'),
          stale: textIn(kept, '.acct-stale'),
          meter: !!kept.querySelector('.meter-fill'),
          used: textIn(kept, '.meter-pct'),
          mark_color: keptMark ? color(keptMark, 'color') : null,
          mark_border: keptMark ? color(keptMark, 'borderTopColor') : null,
          stale_color: color(plain.querySelector('.acct-stale'), 'color'),
          stale_border: color(plain.querySelector('.acct-stale'), 'borderTopColor')
        },
        plain_mark: textIn(plain, '.acct-kept'),
        plain_meter: !!plain.querySelector('.meter-fill'),
        reason_colors: Array.prototype.map.call(
          byId(SEAT_ROW).querySelectorAll('.acct-place-reason'),
          function (n) { return color(n, 'color'); }
        ).concat([color(byId(CODEX_ROW).querySelector('.acct-place-reason'), 'color')])
      };
    });
  });

  // A ranking that holds the labeled seat back for every model, low on room
  // for two and rate limited for the third, and ranks Codex on pace for two
  // models and stale for the third; a pool every seat of which, the
  // Anthropic API-key entry among them, stands on a routine reason for two
  // models; a pool of one ranking the labeled seat first on pace; a pool of
  // one where Codex is not ranked, and one where it is not ranked under a
  // routine reason.
  d.scenario('accounts-placement-collapsed', function () {
    rewriteAccounts(function (data) {
      function place(account, rank, reason) {
        return { account: account, rank: rank, tier: 'roomy', score: 1, reason: reason };
      }
      function claude(seatRank, seatReason, codexRank, codexReason) {
        return [
          place('anthropic#a', seatRank, seatReason),
          place('codex', codexRank, codexReason),
          place('unconfigured#z', 1, 'pace')
        ];
      }
      function routine() {
        return [place('#anthropic', 1, 'pace'), place('anthropic#a', 1, 'no_cap'), place('codex', 2, 'unstarted')];
      }
      usableLogin(data, 'anthropic#a');
      data.placement.pools = [
        { pool: 'claude-pool', model: 'claude-sonnet-4-5', seats: claude(3, 'low_room', 1, 'pace') },
        { pool: 'claude-pool', model: 'claude-haiku-4-5', seats: claude(3, 'low_room', 1, 'pace') },
        { pool: 'claude-pool', model: 'claude-opus-4-7', seats: claude(null, 'rate_limited', 2, 'stale_reading') },
        { pool: 'paced', model: 'claude-sonnet-4-5', seats: routine() },
        { pool: 'paced', model: 'claude-opus-4-7', seats: routine() },
        { pool: 'solo-seat', model: 'claude-opus-4-7', seats: [place('anthropic#a', 1, 'pace')] },
        { pool: 'solo-down', model: 'gpt-5', seats: [place('codex', null, 'breaker_open')] },
        { pool: 'solo-gap', model: 'gpt-5', seats: [place('codex', null, 'unstarted')] }
      ];
    });
    return settled().then(function () {
      return {
        seat: placeSeen(SEAT_ROW),
        codex: placeSeen(CODEX_ROW),
        api_key_places: byId(API_KEY_ROW).querySelectorAll('.acct-place').length,
        api_key_text: byId(API_KEY_ROW).textContent
      };
    });
  });

  // The fixture's ranking, which stands the labeled seat differently for
  // two models, served first with the seat logged out (as the fixture
  // has it) and then with the same seat logged in.
  d.scenario('accounts-placement-unusable', function () {
    rewriteAccounts(function (data, n) {
      if (n > 0) { usableLogin(data, 'anthropic#a'); }
    });
    function seen() {
      var seat = byId(SEAT_ROW);
      return {
        login: textIn(seat, '.acct-login'),
        cause: textIn(seat, '.acct-cause'),
        places: seat.querySelectorAll('.acct-place').length,
        entries: texts(seat, '.acct-place-entry')
      };
    }
    return settled().then(function () {
      return d.acrossRounds('/status', 1, seen);
    }).then(function (out) {
      return { unusable: out.baseline, usable: out.rounds[0] };
    });
  });

  // A panel from a daemon that sends no ranking, then three malformed ones:
  // a ranking that is not a list of pools, a pool and model ranking with no
  // seats, and one that names the same account twice.
  d.scenario('accounts-placement-shapes', function () {
    rewriteAccounts(function (data, n) {
      if (n === 0) { delete data.placement; return; }
      if (n === 1) { data.placement = { pools: 'not a list' }; return; }
      var seats = data.placement.pools[1].seats;
      if (n === 2) { data.placement.pools[1].seats = []; return; }
      seats.push(JSON.parse(JSON.stringify(seats[0])));
    });
    function seen() {
      var body = byId(BODY);
      return {
        places: body.querySelectorAll('.acct-place').length,
        rows: body.querySelectorAll('.acct-seat').length,
        error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length
      };
    }
    return settled().then(function () {
      return d.acrossRounds('/status', 3, seen);
    }).then(function (out) {
      return {
        absent: out.baseline,
        malformed: out.rounds[0],
        no_seats: out.rounds[1],
        repeated: out.rounds[2]
      };
    });
  });

  // The served panel, then the labeled seat reporting its 5 h window twice,
  // then once with its scope given as a number: no window of either can
  // sit in one column.
  d.scenario('accounts-window-shapes', function () {
    rewriteAccounts(function (data, n) {
      var seat = row(data, 'anthropic#a');
      if (n === 1) { seat.windows.push(JSON.parse(JSON.stringify(seat.windows[0]))); }
      if (n === 2) { seat.windows[1].scope = 7; }
    });
    function seen() {
      var body = byId(BODY);
      return {
        rows: body.querySelectorAll('.acct-seat').length,
        error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length,
        jobs: !!document.getElementById('accounts-driver-poll')
      };
    }
    return settled().then(function () {
      return d.acrossRounds('/status', 2, seen);
    }).then(function (out) {
      return { served: out.baseline, repeated: out.rounds[0], scope: out.rounds[1] };
    });
  });

  // ---- drivers -------------------------------------------------------------

  function neutralColor() {
    var probe = document.createElement('span');
    probe.style.backgroundColor = 'var(--faint)';
    document.body.appendChild(probe);
    var value = color(probe, 'backgroundColor');
    probe.remove();
    return value;
  }

  // The jobs with no account configured and the poll switched off, its
  // driver running or not as `window.routectlPollRunning` says, after two
  // sweeps, the last one not clean.
  d.scenario('accounts-poll-switched-off', function () {
    rewriteAccounts(function (data) {
      data.accounts = [];
      data.placement = null;
      data.poll_switched_off = true;
      data.poll_driver.running = window.routectlPollRunning;
      data.poll_driver.sweeps = 2;
      data.poll_driver.last_sweep_ms = data.refresh_driver.last_sweep_ms;
      data.poll_driver.last_good_sweep_ms = data.poll_driver.last_sweep_ms - 60000;
    });
    return d.waitForElement('accounts-driver-poll').then(function () {
      return { refresh: driverSeen('refresh'), poll: driverSeen('poll') };
    });
  });

  function driverSeen(key) {
    var card = byId('accounts-driver-' + key);
    var state = card.querySelector('.acct-driver-state');
    var sweep = card.querySelector('.deflist dt');
    return {
      keys: Array.prototype.map.call(card.querySelectorAll('.deflist dt'), function (dt) {
        return d.shownText(dt);
      }),
      shown: d.shownText(card),
      sweep_title: sweep ? sweep.title || null : null,
      sweep_name: d.accessibleName(sweep),
      state: state.textContent,
      stopped_class: card.classList.contains('acct-driver--stopped'),
      neutral: neutralColor(),
      state_color: color(state, 'color'),
      dot: color(state.querySelector('.acct-state-dot'), 'backgroundColor')
    };
  }

  // The lines a key's own text runs over (its visually hidden hint aside),
  // and where the key and its value start.
  function keyLayout(dt) {
    var range = document.createRange();
    range.selectNodeContents(dt.firstChild);
    var tops = [];
    Array.prototype.forEach.call(range.getClientRects(), function (r) {
      var top = Math.round(r.top);
      if (tops.indexOf(top) < 0) { tops.push(top); }
    });
    return {
      key: dt.firstChild.textContent,
      lines: tops.length,
      key_left: Math.round(dt.getBoundingClientRect().left),
      value_left: Math.round(dt.nextElementSibling.getBoundingClientRect().left)
    };
  }

  // Every job card's keys as laid out, with the window and text size the
  // page ran at.
  d.scenario('accounts-driver-key-lines', function () {
    rewriteAccounts(function (data) {
      data.poll_driver.last_good_sweep_ms = data.poll_driver.last_sweep_ms - 60000;
    });
    return settled().then(function () {
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        cards: ['refresh', 'poll'].map(function (key) {
          var dts = byId('accounts-driver-' + key).querySelectorAll('.deflist dt');
          return Array.prototype.map.call(dts, keyLayout);
        })
      };
    });
  });

  // The poll driver stopped, its last sweep not a clean one; the refresh
  // driver's last sweep clean.
  d.scenario('accounts-drivers', function () {
    rewriteAccounts(function (data) {
      data.poll_driver.running = false;
      data.poll_driver.last_good_sweep_ms = data.poll_driver.last_sweep_ms - 60000;
      data.refresh_driver.last_good_sweep_ms = data.refresh_driver.last_sweep_ms;
      data.refresh_driver.sweeps = 1392;
    });
    return settled().then(function () {
      var head = document.querySelector('[data-unit="accounts-drivers"] > .card-head');
      return {
        title: textIn(head, '.card-title'),
        hint: textIn(head, '.card-hint'),
        refresh: driverSeen('refresh'),
        poll: driverSeen('poll')
      };
    });
  });
})(window.routectlDriver);
