// Panel states: scenarios for page_browser_states_tests.rs.
//
// A fetch layer over the driver's own. A rule picks, per request, whether
// its answer is held on the page's timers, fails the way an unreachable
// daemon does, comes back with another status, or has its JSON rewritten.
// Every answer handed to the page is counted per path, so a scenario can
// wait for the next one and a test can count the rounds that landed.
(function (d) {
  'use strict';

  var inner = window.fetch;
  var rules = [];
  var answered = {};
  var issued = {};

  function abortError() {
    return new DOMException('The operation was aborted.', 'AbortError');
  }

  function waitMs(ms, signal) {
    return new Promise(function (resolve, reject) {
      if (signal && signal.aborted) { reject(abortError()); return; }
      var timer = setTimeout(function () {
        if (signal) { signal.removeEventListener('abort', onAbort); }
        resolve();
      }, ms);
      function onAbort() { clearTimeout(timer); reject(abortError()); }
      if (signal) { signal.addEventListener('abort', onAbort); }
    });
  }

  function withoutSignal(init) {
    var copy = {};
    Object.keys(init || {}).forEach(function (k) { if (k !== 'signal') { copy[k] = init[k]; } });
    return copy;
  }

  function ruleFor(entry) {
    var picked = null;
    rules.forEach(function (rule) { picked = rule(entry) || picked; });
    return picked || {};
  }

  function countAnswer(path) {
    answered[path] = (answered[path] || 0) + 1;
  }

  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    var entry = {
      path: url.pathname,
      method: (init && init.method) || 'GET',
      body: (init && typeof init.body === 'string') ? JSON.parse(init.body) : null
    };
    issued[entry.path] = (issued[entry.path] || 0) + 1;
    var rule = ruleFor(entry);
    // A deaf rule delivers the answer even after the page aborted the
    // request, as a fetch that ignores its signal would.
    var signal = rule.ignoreAbort ? null : (init && init.signal);
    return inner(input, rule.ignoreAbort ? withoutSignal(init) : init).then(function (resp) {
      return resp.text().then(function (text) {
        return waitMs(rule.ms || 0, signal).then(function () {
          countAnswer(entry.path);
          if (isSeriesQuery(entry)) { countAnswer(SERIES_ANSWERS); }
          if (rule.fail) { throw new TypeError('Failed to fetch'); }
          var body = rule.rewrite ? JSON.stringify(rule.rewrite(JSON.parse(text))) : text;
          return new Response(rule.status ? '' : body, {
            status: rule.status || resp.status,
            headers: resp.headers
          });
        });
      });
    });
  };

  // Answers to the bucketed QUERY Now reads, counted apart from Traffic's.
  var SERIES_ANSWERS = 'series query';

  function answers(path) { return answered[path] || 0; }

  function requestsIssued(path) { return issued[path] || 0; }

  function nextAnswer(path, limitMs) {
    var target = answers(path) + 1;
    return d.waitUntil('the next ' + path + ' answer', function () {
      return answers(path) >= target;
    }, limitMs);
  }

  function isAggregate(entry) { return entry.path === '/status'; }

  function isWeekQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && entry.body.window === 'week';
  }

  function query(selector) { return document.querySelector(selector); }

  function textOf(selector) {
    var node = query(selector);
    return node ? node.textContent : null;
  }

  function errorCards(root) {
    return root.querySelectorAll('.unavailable-msg, .incompatible-msg').length;
  }

  var UNREACHABLE = 'the daemon cannot be reached';

  function stripSaysUnreachable() {
    var note = document.getElementById('verdict-note');
    return !note.hidden && note.textContent.indexOf(UNREACHABLE) >= 0;
  }

  function bannerShown() {
    var banner = document.getElementById('banner');
    return banner.hidden ? null : { text: banner.textContent, class_name: banner.className };
  }

  // The tab badges shown, as `view: text`; a hidden badge is left out.
  function badgesShown() {
    var out = {};
    Array.prototype.forEach.call(document.querySelectorAll('.tab-badge'), function (node) {
      if (!node.hidden) { out[node.id.replace(/^badge-/, '')] = node.textContent; }
    });
    return out;
  }

  // The Accounts table heads as drawn: each table's head cells, in order.
  function accountsHeads() {
    return Array.prototype.map.call(document.querySelectorAll('#body-accounts .acct-table thead tr'),
      function (tr) {
        return Array.prototype.map.call(tr.children, function (th) { return th.textContent; });
      });
  }

  // ---- a failed refresh keeps what the source rendered ------------------

  var CONFIG_TOGGLE = 'config-models-kglm-toggle';
  var CONFIG_FIGURE = '#body-config .cfgstrip';
  var CONFIG_SECTION = '#body-config [data-source="config"]';

  function configObservation(toggle, strip) {
    var section = query(CONFIG_SECTION);
    return {
      same_toggle: toggle === document.getElementById(CONFIG_TOGGLE),
      same_figure_node: strip === query(CONFIG_FIGURE),
      connected: toggle.isConnected && strip.isConnected,
      figure: textOf(CONFIG_FIGURE),
      section_stale: !!section && section.classList.contains('section--stale'),
      status: textOf('#status-config'),
      error_cards: errorCards(document.getElementById('body-config'))
    };
  }

  d.scenario('states-failure-after-good-round', function () {
    var failing = false;
    rules.push(function (entry) { return (failing && isAggregate(entry)) ? { fail: true } : null; });
    var toggle = null;
    var strip = null;
    var out = {};
    return d.waitForElement(CONFIG_TOGGLE).then(function (node) {
      toggle = node;
      return nextAnswer('/status');
    }).then(function () {
      strip = query(CONFIG_FIGURE);
      out.good = configObservation(toggle, strip);
      failing = true;
      return d.waitUntil('a not-current status line', function () {
        return textOf('#status-config') !== '';
      });
    }).then(function () {
      out.failed = configObservation(toggle, strip);
      failing = false;
      return d.waitUntil('the recovery', function () {
        return textOf('#status-config') === '';
      }, 30000);
    }).then(function () {
      out.recovered = configObservation(toggle, strip);
      return out;
    });
  });

  // The top of the view's section, read in its start-up state from the
  // page's own DOMContentLoaded handler and again once the error card is up.
  d.scenario('states-failure-on-first-round', function () {
    rules.push(function (entry) { return isAggregate(entry) ? { fail: true } : null; });
    function sectionTop() {
      var section = query(CONFIG_SECTION);
      return section ? Math.round(section.offsetTop) : null;
    }
    var startTop = null;
    document.addEventListener('DOMContentLoaded', function () { startTop = sectionTop(); });
    return d.waitUntil('an error card in Config', function () {
      return query('#body-config .unavailable-msg');
    }).then(function () {
      return {
        section_top: { start_up: startTop, failed: sectionTop() },
        card: textOf('#body-config .unavailable-msg'),
        status: textOf('#status-config'),
        error_cards: errorCards(document.getElementById('body-config')),
        verdict: textOf('#verdict-text'),
        verdict_note: textOf('#verdict-note'),
        banner: bannerShown()
      };
    });
  });

  // ---- a section with its own state is drawn while another loads ---------

  // The source Now's Providers section reads.
  var SERIES_SOURCE = 'query_series';

  // One Now section, by the source it reads: whether it is drawn, its
  // title, the text of its state card and its layout top.
  function nowSection(source) {
    var section = query('#body-now [data-source="' + source + '"]');
    if (!section) { return null; }
    var title = section.querySelector('.card-title');
    var card = section.querySelector('.unavailable-msg, .incompatible-msg');
    return {
      drawn: !section.hidden && section.getClientRects().length > 0,
      title: title ? title.textContent : null,
      loading: !!section.querySelector('.skeleton'),
      card: card ? card.textContent : null,
      top: Math.round(section.offsetTop)
    };
  }

  function accountsDown(json) {
    var panel = json.panels.accounts;
    json.panels.accounts = {
      schema_version: panel.schema_version,
      as_of: panel.as_of,
      unavailable: 'store_unreadable'
    };
    return json;
  }

  // Now with the accounts panel unavailable and the series QUERY held: read
  // while the QUERY is held and again once it has landed.
  d.scenario('states-accounts-down-while-series-held', function () {
    rules.push(function (entry) { return isAggregate(entry) ? { rewrite: accountsDown } : null; });
    rules.push(function (entry) { return isSeriesQuery(entry) ? { ms: 3000 } : null; });
    var out = {};
    return d.waitUntil('the first /status answer', function () {
      return answers('/status') >= 1;
    }).then(function () {
      out.held = { series: nowSection(SERIES_SOURCE), accounts: nowSection('accounts') };
      return d.waitUntil('the series answer', function () { return answers(SERIES_ANSWERS) >= 1; }, 10000);
    }).then(function () {
      out.landed = { series: nowSection(SERIES_SOURCE), accounts: nowSection('accounts') };
      return out;
    });
  });

  // ---- an invalid health payload costs the sections that read it --------

  function brokenHealth(json) {
    json.panels.health.data = { targets: 7, pools: 7, seat_driver: 7 };
    return json;
  }

  function sectionsOf(view) {
    var body = document.getElementById('body-' + view);
    var sections = body.querySelectorAll('[data-source]');
    return {
      sections: Array.prototype.map.call(sections, function (s) {
        return {
          source: s.getAttribute('data-source'),
          error_cards: errorCards(s),
          text_length: s.textContent.trim().length
        };
      }),
      error_cards: errorCards(body),
      status: textOf('#status-' + view)
    };
  }

  function settledView(view) {
    return d.waitUntil(view + ' to settle', function () {
      var body = document.getElementById('body-' + view);
      return body.childElementCount > 0 && !body.querySelector('.skeleton');
    });
  }

  function visit(view) {
    return function () {
      document.getElementById('tab-' + view).click();
      return settledView(view).then(function () { return sectionsOf(view); });
    };
  }

  d.scenario('states-invalid-health', function () {
    rules.push(function (entry) { return isAggregate(entry) ? { rewrite: brokenHealth } : null; });
    var out = { views: {} };
    var chain = settledView('accounts').then(function () {
      out.views.accounts = sectionsOf('accounts');
    });
    ['models', 'now', 'traffic'].forEach(function (view) {
      chain = chain.then(visit(view)).then(function (seen) { out.views[view] = seen; });
    });
    return chain.then(function () {
      out.rounds_before = answers('/status');
      return d.sleep(11000);
    }).then(function () {
      out.rounds_after = answers('/status');
      out.poll = textOf('#poll-label');
      return out;
    });
  });

  // ---- missing data reads as unavailable, never as a zero ---------------

  // The accounts panel answers without its usage-poll driver's sweep count;
  // health without the first pool's usable count, and its pool list absent
  // altogether once `noPools` is set.
  function withoutData(json) {
    delete json.panels.accounts.data.poll_driver.sweeps;
    delete json.panels.health.data.pools[0].eligible;
    return json;
  }

  // A key's hint: its title, or null when it carries none.
  function keyHint(root, term) {
    var terms = root ? root.querySelectorAll('dt') : [];
    for (var i = 0; i < terms.length; i++) {
      if (d.shownText(terms[i]) === term) { return terms[i].title || null; }
    }
    return null;
  }

  function poolHint(pool) {
    var group = document.getElementById('accounts-pool-' + pool);
    var hint = group ? group.querySelector('.card-hint') : null;
    return hint ? hint.textContent : null;
  }

  function accountsReading() {
    var body = document.getElementById('body-accounts');
    var seat = document.getElementById('accounts-row-kseats-kanthropic_23_a');
    return {
      sweeps: keyHint(document.getElementById('accounts-driver-poll'), 'Last sweep'),
      seats_pool: poolHint('kseats'),
      backup_pool: poolHint('kbackup'),
      seat_window: seat ? seat.querySelector('.meter-pct').textContent : null,
      error_cards: errorCards(body)
    };
  }

  d.scenario('states-missing-data', function () {
    var missing = false;
    rules.push(function (entry) {
      return (missing && isAggregate(entry)) ? { rewrite: withoutData } : null;
    });
    var out = {};
    return settledView('accounts').then(function () {
      out.present = accountsReading();
      missing = true;
      return nextAnswer('/status');
    }).then(function () {
      return d.sleep(200);
    }).then(function () {
      out.missing = accountsReading();
      return out;
    });
  });

  // The health panel answers with no pool list: the pool headers say their
  // count is not available while every account row keeps rendering.
  d.scenario('states-pool-counts-unavailable', function () {
    rules.push(function (entry) {
      return isAggregate(entry) ? {
        rewrite: function (json) { delete json.panels.health.data.pools; return json; }
      } : null;
    });
    return settledView('accounts').then(function () {
      return accountsReading();
    });
  });

  // ---- a range change is pending until its answer applies ---------------

  var TRAFFIC_FIGURES = '#traffic-groups tbody';

  function trafficObservation() {
    var pane = document.getElementById('pane-traffic');
    return {
      busy: pane.getAttribute('aria-busy'),
      pending_class: pane.classList.contains('pane--pending'),
      week_pressed: d.rangeButton('week').getAttribute('aria-pressed'),
      figures: textOf(TRAFFIC_FIGURES),
      cards: document.querySelectorAll('#traffic-groups tr.exp-row').length,
      error_cards: errorCards(document.getElementById('body-traffic'))
    };
  }

  function pendingScenario(name, weekRule, afterClick) {
    d.scenario(name, function () {
      var out = {};
      rules.push(function (entry) { return isWeekQuery(entry) ? weekRule : null; });
      return d.waitUntil('traffic figures', function () { return query(TRAFFIC_FIGURES); })
        .then(function () {
          out.before = trafficObservation();
          out.query_answers_at_click = answers('/status/query');
          d.pickWindow('week');
          return d.sleep(100);
        })
        .then(function () {
          out.held_early = trafficObservation();
          return afterClick(out);
        })
        .then(function () {
          return d.waitUntil('the pane to stop being busy', function () {
            return !document.getElementById('pane-traffic').hasAttribute('aria-busy');
          }, 20000);
        })
        .then(function () { return d.sleep(500); })
        .then(function () {
          out.applied = trafficObservation();
          return out;
        });
    });
  }

  pendingScenario('states-range-pending-held', { ms: 3000 }, function (out) {
    return d.sleep(2500).then(function () { out.held_late = trafficObservation(); });
  });

  pendingScenario('states-range-pending-fails', { ms: 1500, status: 503 }, function () {
    return Promise.resolve();
  });

  // Week is superseded by Month while both are held. The Week answer is
  // delivered first, even though the page aborted it, and must not end the
  // pending state; Month's answer, delivered later, does.
  function isMonthQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && entry.body.window === 'month';
  }

  pendingScenario('states-range-pending-superseded', { ms: 1500, ignoreAbort: true }, function (out) {
    rules.push(function (entry) { return isMonthQuery(entry) ? { ms: 4000 } : null; });
    d.pickWindow('month');
    return d.waitUntil('the superseded week answer', function () {
      return answers('/status/query') >= out.query_answers_at_click + 1;
    }).then(function () {
      return d.sleep(200);
    }).then(function () {
      out.after_superseded = trafficObservation();
      out.month_pressed = d.rangeButton('month').getAttribute('aria-pressed');
    });
  });

  // ---- a selection changed on another view resets the query sources -------

  function isAliasQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && entry.body.group_by === 'alias';
  }

  function trafficCards() {
    var names = document.querySelectorAll('#traffic-groups tr.exp-row > th');
    return Array.prototype.map.call(names, function (n) { return n.textContent; });
  }

  function paneBusy(view) {
    return document.getElementById('pane-' + view).getAttribute('aria-busy');
  }

  function crossViewObservation() {
    var obs = trafficObservation();
    obs.labels = trafficCards();
    obs.now_busy = paneBusy('now');
    obs.accounts_busy = paneBusy('accounts');
    return obs;
  }

  function isSeriesQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && !!entry.body.bucket;
  }

  function nowRequestsTile() {
    var tiles = document.querySelectorAll('#body-now .kpi');
    for (var i = 0; i < tiles.length; i++) {
      if (tiles[i].querySelector('.kpi-label').textContent === 'Requests') {
        return tiles[i].querySelector('.kpi-value');
      }
    }
    return null;
  }

  function nowObservation(tile) {
    var current = nowRequestsTile();
    return {
      figure: current ? current.textContent : null,
      same_node: !!tile && tile === current,
      connected: !!tile && tile.isConnected,
      skeleton: !!document.querySelector('#body-now .skeleton'),
      error_cards: errorCards(document.getElementById('body-now')),
      busy: paneBusy('now')
    };
  }

  // Now populated first, then Traffic grouped by model, then Accounts, then an
  // address naming the alias grouping applied there, then Traffic again with
  // the alias answer held, then Now again with its next answer held: the
  // grouping is not in Now's request, so its payload is still the answer.
  d.scenario('states-group-changed-on-another-view', function () {
    var out = {};
    var holdSeries = false;
    var nowTile = null;
    rules.push(function (entry) { return isAliasQuery(entry) ? { ms: 3000 } : null; });
    rules.push(function (entry) {
      return (holdSeries && isSeriesQuery(entry)) ? { ms: 3000 } : null;
    });
    return d.waitUntil('the Now requests figure', nowRequestsTile)
      .then(function () {
        nowTile = nowRequestsTile();
        out.now_before = nowObservation(nowTile);
        document.getElementById('tab-traffic').click();
        return d.waitUntil('traffic cards', function () { return query(TRAFFIC_FIGURES); });
      })
      .then(function () {
        out.before = crossViewObservation();
        document.getElementById('tab-accounts').click();
        return settledView('accounts');
      })
      .then(function () {
        location.hash = '#accounts?group=alias';
        return d.waitUntil('the alias address applied', function () {
          return location.hash === '#accounts?group=alias';
        });
      })
      .then(function () { return d.sleep(200); })
      .then(function () {
        out.on_accounts = crossViewObservation();
        document.getElementById('tab-traffic').click();
        return d.sleep(100);
      })
      .then(function () {
        out.held = crossViewObservation();
        return d.waitUntil('the pane to stop being busy', function () {
          return !paneBusy('traffic');
        }, 20000);
      })
      .then(function () { return d.sleep(300); })
      .then(function () {
        out.applied = crossViewObservation();
        out.pressed_group = textOf('#body-traffic .gbbtn[aria-pressed="true"]');
        out.series_answers_before_return = answers(SERIES_ANSWERS);
        holdSeries = true;
        document.getElementById('tab-now').click();
        return d.sleep(100);
      })
      .then(function () {
        out.now_returned = nowObservation(nowTile);
        out.series_answers_at_return = answers(SERIES_ANSWERS);
        return out;
      });
  });

  // ---- a malformed query payload is an error card, never a zero ----------

  var QUERY_FAULTS = {
    'missing-totals-errors': function (data) { delete data.totals.errors; },
    'group-missing-a-metric': function (data) { delete data.groups[0].metrics.input_tokens; },
    'malformed-series-bucket': function (data) { data.series.buckets[0].metrics = null; },
    'missing-earliest-ms': function (data) { delete data.earliest_ms; },
    'source-without-an-amount': function (data) {
      data.totals.credential_sources = { client_provided: { requests: 1 } };
    },
    'missing-price-without-model': function (data) {
      data.totals.missing_prices = [{ dimension: 'output', config_key: null }];
    }
  };

  function viewReading(view) {
    var body = document.getElementById('body-' + view);
    return {
      error_card: textOf('#body-' + view + ' [data-source] .unavailable-msg'),
      error_cards: errorCards(body),
      figures: body.querySelectorAll('tr.exp-row, .kpi').length
    };
  }

  function queryFaultScenario(fault, view) {
    d.scenario('states-query-' + fault, function () {
      var broken = false;
      rules.push(function (entry) {
        if (!broken || entry.method !== 'QUERY') { return null; }
        return {
          rewrite: function (json) { QUERY_FAULTS[fault](json.data); return json; }
        };
      });
      var out = {};
      return settledView(view).then(function () {
        out.present = viewReading(view);
        broken = true;
        return nextAnswer('/status/query', 15000);
      }).then(function () {
        return d.sleep(300);
      }).then(function () {
        out.broken = viewReading(view);
        return out;
      });
    });
  }

  queryFaultScenario('missing-totals-errors', 'traffic');
  queryFaultScenario('group-missing-a-metric', 'traffic');
  queryFaultScenario('malformed-series-bucket', 'now');
  queryFaultScenario('missing-earliest-ms', 'traffic');
  queryFaultScenario('source-without-an-amount', 'traffic');
  queryFaultScenario('missing-price-without-model', 'traffic');

  // ---- a stale section reports its own source's last success -------------

  d.scenario('states-query-stale-time', function () {
    var failing = false;
    rules.push(function (entry) {
      return (failing && entry.method === 'QUERY') ? { fail: true } : null;
    });
    var out = {};
    return d.waitUntil('traffic figures', function () { return query(TRAFFIC_FIGURES); })
      .then(function () {
        failing = true;
        return d.waitUntil('a stale traffic status line', function () {
          return (textOf('#status-traffic') || '').indexOf('Stale: ') === 0;
        }, 15000);
      })
      .then(function () {
        out.first = textOf('#status-traffic');
        out.rounds_at_first = answers('/status');
        return nextAnswer('/status', 10000);
      })
      .then(function () { return nextAnswer('/status', 10000); })
      .then(function () { return d.sleep(200); })
      .then(function () {
        out.later = textOf('#status-traffic');
        out.rounds_later = answers('/status');
        out.figures = textOf(TRAFFIC_FIGURES);
        return out;
      });
  });

  // ---- an unreachable daemon marks the query sections stale too ----------

  var TRAFFIC_SECTION = '#body-traffic [data-source="query"]';

  function trafficOutageObservation(figures) {
    var section = query(TRAFFIC_SECTION);
    var body = document.getElementById('body-traffic');
    return {
      figure: textOf(TRAFFIC_FIGURES),
      same_figure_node: !!figures && figures === query(TRAFFIC_FIGURES),
      connected: !!figures && figures.isConnected,
      section_stale: !!section && section.classList.contains('section--stale'),
      status: textOf('#status-traffic'),
      verdict: textOf('#verdict-text'),
      verdict_note: textOf('#verdict-note'),
      banner: bannerShown(),
      zero_figures: body.querySelectorAll('.mag-zero').length,
      error_cards: errorCards(body)
    };
  }

  d.scenario('states-outage-marks-query-stale', function () {
    var down = false;
    rules.push(function (entry) {
      return (down && (isAggregate(entry) || entry.method === 'QUERY')) ? { fail: true } : null;
    });
    var out = {};
    var figures = null;
    return d.waitUntil('the Now requests figure', nowRequestsTile)
      .then(function () {
        document.getElementById('tab-traffic').click();
        return d.waitUntil('traffic figures', function () { return query(TRAFFIC_FIGURES); });
      })
      .then(function () { return nextAnswer('/status'); })
      .then(function () { return d.sleep(200); })
      .then(function () {
        figures = query(TRAFFIC_FIGURES);
        out.good = trafficOutageObservation(figures);
        down = true;
        return d.waitUntil('the aggregate to fail', stripSaysUnreachable, 15000);
      })
      .then(function () { return d.sleep(500); })
      .then(function () {
        out.down = trafficOutageObservation(figures);
        down = false;
        return d.waitUntil('the query section to recover', function () {
          var section = query(TRAFFIC_SECTION);
          return !!section && !section.classList.contains('section--stale') &&
            textOf(TRAFFIC_FIGURES) !== out.down.figure;
        }, 45000);
      })
      .then(function () { return d.sleep(300); })
      .then(function () {
        out.recovered = trafficOutageObservation(figures);
        return out;
      });
  });

  // ---- the strip names why a refresh failed ------------------------------

  // How the aggregate fails in each mode: the way an unreachable daemon does,
  // a 503, or an answer held past the page's own abort budget.
  var FAILURE_RULES = {
    unreachable: { fail: true },
    overloaded: { status: 503 },
    timeout: { ms: 10000 }
  };

  function failureObservation() {
    return {
      note: textOf('#verdict-note'),
      banner: bannerShown(),
      verdict: textOf('#verdict-text'),
      status: textOf('#status-accounts'),
      heads: accountsHeads(),
      traffic_stale: document.querySelectorAll('#body-accounts .acct-traffic--stale').length,
      badges: badgesShown()
    };
  }

  // A good round, then each mode in turn, observed once a round issued under
  // that mode has failed: the page issues its next aggregate request only
  // after the previous answer (or failure) has been handled.
  function failureSequenceScenario(modes) {
    var mode = null;
    rules.push(function (entry) {
      return (isAggregate(entry) && mode !== null) ? FAILURE_RULES[mode] : null;
    });
    var steps = [];
    function failWith(next) {
      mode = next;
      var target = requestsIssued('/status') + 2;
      return d.waitUntil('a failed ' + next + ' round', function () {
        return requestsIssued('/status') >= target;
      }, 60000).then(function () {
        return d.sleep(300);
      }).then(function () {
        var seen = failureObservation();
        seen.mode = next;
        steps.push(seen);
      });
    }
    var answered = nextAnswer('/status').then(function () {
      return d.waitUntil('the seat traffic', function () {
        return query('#body-accounts .acct-traffic-req');
      }, 30000);
    }).then(function () {
      var seen = failureObservation();
      seen.mode = 'live';
      steps.push(seen);
    });
    return modes.reduce(function (chain, next) {
      return chain.then(function () { return failWith(next); });
    }, answered).then(function () { return { steps: steps }; });
  }

  // Every change to the verdict note, a live region, from the moment this
  // is called.
  function recordNoteChanges() {
    var seen = [];
    new MutationObserver(function (records) {
      records.forEach(function (r) { seen.push({ type: r.type, attribute: r.attributeName }); });
    }).observe(document.getElementById('verdict-note'),
      { childList: true, characterData: true, attributes: true, subtree: true });
    return seen;
  }

  function noteSays(words) {
    return function () {
      var note = document.getElementById('verdict-note');
      return !note.hidden && note.textContent.indexOf(words) >= 0;
    };
  }

  // Once the overload's note is up, two more overloaded rounds, then one
  // timed out: the note's changes are taken over the repeats, then over the
  // timeout.
  d.scenario('states-note-repeats', function () {
    var mode = null;
    rules.push(function (entry) {
      return (isAggregate(entry) && mode !== null) ? FAILURE_RULES[mode] : null;
    });
    var out = {};
    var seen = null;
    function failedRounds(n) {
      var target = requestsIssued('/status') + n + 1;
      return d.waitUntil(n + ' failed rounds', function () {
        return requestsIssued('/status') >= target;
      }, 60000);
    }
    return nextAnswer('/status').then(function () {
      mode = 'overloaded';
      return d.waitUntil('the overload note', noteSays('overloaded'), 60000);
    }).then(function () {
      seen = recordNoteChanges();
      out.rounds_before = answers('/status');
      return failedRounds(2);
    }).then(function () {
      out.rounds_after = answers('/status');
      out.repeated = seen.splice(0);
      out.repeated_note = textOf('#verdict-note');
      mode = 'timeout';
      return d.waitUntil('the timeout note', noteSays('timed out'), 60000);
    }).then(function () {
      out.changed = seen.splice(0);
      out.changed_note = textOf('#verdict-note');
      return out;
    });
  });

  // The view's first section, the error card, the banner, the badges and
  // the strip from the page's own start-up through a first round that fails
  // the way `mode` does, and once the daemon answers again.
  d.scenario('states-first-round-fails', function () {
    var mode = window.routectlStatesFailure;
    var failing = true;
    rules.push(function (entry) {
      return (failing && isAggregate(entry)) ? FAILURE_RULES[mode] : null;
    });
    // The section's layout top on the page, through its offset parents, so
    // the pane's entrance transform does not count.
    function firstTop() {
      var node = query('#body-now .view-section');
      if (!node) { return null; }
      var top = 0;
      for (; node; node = node.offsetParent) { top += node.offsetTop; }
      return top;
    }
    function seen() {
      return {
        section_top: firstTop(),
        error_cards: errorCards(document.getElementById('body-now')),
        status: textOf('#status-now'),
        note: textOf('#verdict-note'),
        verdict: textOf('#verdict-text'),
        banner: bannerShown(),
        badges: badgesShown()
      };
    }
    var out = {};
    document.addEventListener('DOMContentLoaded', function () { out.start_up = seen(); });
    return d.waitUntil('an error card on Now', function () {
      return query('#body-now .unavailable-msg') && requestsIssued('/status') >= 2;
    }, 60000).then(function () {
      return d.sleep(300);
    }).then(function () {
      out.failed = seen();
      failing = false;
      return d.waitUntil('the recovered strip', function () {
        return document.getElementById('verdict-note').hidden &&
          textOf('#verdict-text') !== 'Checking routing state';
      }, 60000);
    }).then(function () {
      return d.sleep(300);
    }).then(function () {
      out.recovered = seen();
      return out;
    });
  });

  d.scenario('states-fails-unreachable', function () {
    return failureSequenceScenario(['unreachable']);
  });

  d.scenario('states-fails-overloaded', function () {
    return failureSequenceScenario(['overloaded']);
  });

  d.scenario('states-fails-timeout', function () {
    return failureSequenceScenario(['timeout']);
  });

  d.scenario('states-fails-overloaded-then-unreachable', function () {
    return failureSequenceScenario(['overloaded', 'unreachable']);
  });

  // ---- an outage while a query is held leaves that query to its answer ---

  var NOW_SECTION = '#body-now [data-source="query_series"]';

  function isAllTrafficQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && entry.body.window === 'all' &&
      !entry.body.bucket;
  }

  function heldTrafficObservation() {
    var section = query(TRAFFIC_SECTION);
    return {
      busy: paneBusy('traffic'),
      section_stale: !!section && section.classList.contains('section--stale'),
      figures: textOf(TRAFFIC_FIGURES),
      status: textOf('#status-traffic'),
      error_cards: errorCards(document.getElementById('body-traffic')),
      aggregate_failed: stripSaysUnreachable()
    };
  }

  function nowSectionObservation() {
    var section = query(NOW_SECTION);
    var tile = nowRequestsTile();
    return {
      present: !!section,
      section_stale: !!section && section.classList.contains('section--stale'),
      figure: tile ? tile.textContent : null,
      error_cards: errorCards(document.getElementById('body-now'))
    };
  }

  // Now answered at the all-time range, then Traffic opened at that range with
  // its QUERY held. The aggregate fails while it is held, and the held answer
  // lands before the aggregate recovers. After recovery Now is reopened with
  // its own next answer held: it reads stale until that answer lands.
  d.scenario('states-outage-while-query-held', function () {
    var out = {};
    var aggregateDown = false;
    var holdTraffic = false;
    var holdSeries = false;
    rules.push(function (entry) {
      return (aggregateDown && isAggregate(entry)) ? { fail: true } : null;
    });
    rules.push(function (entry) {
      return (holdTraffic && isAllTrafficQuery(entry)) ? { ms: 9000 } : null;
    });
    rules.push(function (entry) {
      return (holdSeries && isSeriesQuery(entry)) ? { ms: 3000 } : null;
    });
    return d.waitUntil('the Now requests figure', nowRequestsTile)
      .then(function () {
        out.now_answered = nowSectionObservation();
        holdTraffic = true;
        out.traffic_queries_at_open = requestsIssued('/status/query');
        document.getElementById('tab-traffic').click();
        return d.sleep(100);
      })
      .then(function () {
        out.held = heldTrafficObservation();
        aggregateDown = true;
        return d.waitUntil('the aggregate to fail', stripSaysUnreachable, 15000);
      })
      .then(function () { return d.sleep(300); })
      .then(function () {
        out.during = heldTrafficObservation();
        out.traffic_answers_during = answers('/status/query');
        return d.waitUntil('the held Traffic answer', function () {
          return query(TRAFFIC_FIGURES);
        }, 15000);
      })
      .then(function () {
        out.answered = heldTrafficObservation();
        out.traffic_queries_answered = requestsIssued('/status/query');
        aggregateDown = false;
        return d.waitUntil('the aggregate to recover', function () {
          return !stripSaysUnreachable();
        }, 40000);
      })
      .then(function () {
        holdSeries = true;
        document.getElementById('tab-now').click();
        return d.sleep(100);
      })
      .then(function () {
        out.now_reopened = nowSectionObservation();
        return d.waitUntil('Now to be current again', function () {
          var seen = nowSectionObservation();
          return seen.present && !seen.section_stale;
        }, 15000);
      })
      .then(function () {
        out.now_live = nowSectionObservation();
        return out;
      });
  });

  // ---- a busy ledger after a switch away is not the page's own abort ------

  function busyEnvelope(json) {
    return { schema_version: json.schema_version, as_of: null, data: null, unavailable: 'db_busy' };
  }

  function isTrafficQuery(entry) {
    return entry.method === 'QUERY' && !!entry.body && !entry.body.bucket &&
      entry.body.group_by !== 'seat';
  }

  // From a held Traffic QUERY, `leave` moves the selection while the QUERY is
  // still out; every QUERY answered after it is a busy ledger. Reports how
  // many QUERYs the page sent in the 2.5 s after the first busy answer, and
  // what Traffic shows then.
  function busyAfterScenario(name, leave) {
    d.scenario(name, function () {
      var out = {};
      var holding = false;
      var busy = false;
      rules.push(function (entry) {
        return (holding && isTrafficQuery(entry)) ? { ms: 2000 } : null;
      });
      rules.push(function (entry) {
        return (busy && isTrafficQuery(entry)) ? { rewrite: busyEnvelope } : null;
      });
      return d.waitUntil('traffic figures', function () { return query(TRAFFIC_FIGURES); })
        .then(function () {
          holding = true;
          d.pickWindow('week');
          return d.sleep(200);
        })
        .then(function () {
          out.week_held = requestsIssued('/status/query');
          holding = false;
          busy = true;
          return leave();
        })
        .then(function () {
          out.answers_before_busy = answers('/status/query');
          return d.waitUntil('the first busy answer', function () {
            return answers('/status/query') > out.answers_before_busy;
          }, 15000);
        })
        .then(function () {
          out.queries_at_busy = requestsIssued('/status/query');
          return d.sleep(2500);
        })
        .then(function () {
          out.queries_after = requestsIssued('/status/query') - out.queries_at_busy;
          out.traffic = heldTrafficObservation();
          out.card = textOf('#body-traffic [data-source="query"] .unavailable-msg');
          return out;
        });
    });
  }

  // Away to Config (no QUERY), then back to Traffic: the round sent on return
  // supersedes nothing.
  busyAfterScenario('states-busy-after-switch-away', function () {
    document.getElementById('tab-config').click();
    return settledView('config').then(function () {
      return d.sleep(300);
    }).then(function () {
      document.getElementById('tab-traffic').click();
    });
  });

  // The control: Month supersedes the held Week QUERY, so a busy answer to
  // Month is the page's own abandoned read still holding the ledger.
  busyAfterScenario('states-busy-after-superseding', function () {
    d.pickWindow('month');
    return Promise.resolve();
  });
})(window.routectlDriver);
