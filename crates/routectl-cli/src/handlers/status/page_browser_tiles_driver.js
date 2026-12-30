// ---- scenarios: a KPI tile sparkline draws what each bucket reported -----
//
// Test-only snippet injected after page_browser_driver.js. Each scenario
// replaces the Now series with a synthetic six-bucket grid, one bucket width
// apart, so a gap in a drawn line can only come from a bucket's own value.
// The n-th series answer takes the n-th entry of the scenario's `rounds`
// (the last repeats), and every bucket's metrics start as a copy of the
// fixture's first bucket with the round's per-bucket overrides applied.
(function (d) {
  'use strict';

  var BUCKETS = 6;

  // `rounds[r][field]` is a six-value array for that field, or absent to keep
  // the fixture's value.
  function rewriteSeries(rounds) {
    var served = 0;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      var round = rounds[Math.min(served, rounds.length - 1)];
      served += 1;
      panel.data.series.buckets = syntheticBuckets(panel.data.series, round);
      return JSON.stringify(panel);
    });
  }

  function syntheticBuckets(series, round) {
    var first = series.buckets[0];
    var out = [];
    for (var i = 0; i < BUCKETS; i++) {
      var metrics = JSON.parse(JSON.stringify(first.metrics));
      Object.keys(round).forEach(function (field) { metrics[field] = round[field][i]; });
      out.push({ start_ms: first.start_ms + i * series.bucket_ms, metrics: metrics });
    }
    return out;
  }

  function tileByLabel(label) {
    var tiles = document.querySelectorAll('#body-now .kpi');
    for (var i = 0; i < tiles.length; i++) {
      var l = tiles[i].querySelector('.kpi-label');
      if (l && d.shownText(l) === label) { return tiles[i]; }
    }
    return null;
  }

  function points(node) {
    return node.getAttribute('points').split(' ').map(function (pair) {
      return pair.split(',').map(Number);
    });
  }

  // Every polyline of the tile's sparkline as its points, split by series.
  function sparkOf(label) {
    var tile = tileByLabel(label);
    if (!tile) { throw new Error('no KPI tile labelled ' + label); }
    var svg = tile.querySelector('svg.spark');
    var out = { a: [], b: [], polygons: svg.querySelectorAll('polygon').length };
    Array.prototype.forEach.call(svg.querySelectorAll('polyline'), function (pl) {
      var key = pl.getAttribute('class') === 'series-b' ? 'b' : 'a';
      out[key].push(points(pl));
    });
    return out;
  }

  // Observe `label` after the first series answer, then after each further one.
  function acrossRounds(label, rounds) {
    rewriteSeries(rounds);
    return d.waitUntil('the ' + label + ' tile', function () { return tileByLabel(label); })
      .then(function () {
        var out = [sparkOf(label)];
        var step = Promise.resolve();
        for (var r = 1; r < rounds.length; r++) {
          step = step.then(function () { return d.waitFor('/status/query', 1); })
            .then(function () { out.push(sparkOf(label)); });
        }
        return step.then(function () { return out; });
      });
  }

  var TTFT = 'Time to first token (p50)';

  d.scenario('tiles-ttft-null-bucket', function () {
    return acrossRounds(TTFT, [
      { ttft_p50_ms: [100, 200, 300, 150, 120, 180] },
      { ttft_p50_ms: [100, 200, null, 150, 120, 180] }
    ]);
  });

  d.scenario('tiles-ttft-zero-bucket', function () {
    return acrossRounds(TTFT, [
      { ttft_p50_ms: [100, 200, 0, 150, 120, 180] }
    ]);
  });

  // The fallback count zero in every bucket, then the same above zero in
  // every bucket, then zero in some.
  d.scenario('tiles-flat-lines', function () {
    return acrossRounds('Served by fallback', [
      { fallback_served: [0, 0, 0, 0, 0, 0] },
      { fallback_served: [3, 3, 3, 3, 3, 3] },
      { fallback_served: [0, 0, 3, 0, 0, 0] }
    ]);
  });

  // Totals and buckets whose mean and median disagree, so a tile reading the
  // mean anywhere shows it: the headline, its note and the sparkline.
  d.scenario('tiles-ttft-p50', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      panel.data.totals.ttft_avg_ms = 9400;
      panel.data.totals.ttft_max_ms = 61000;
      panel.data.totals.ttft_p50_ms = 2500;
      panel.data.totals.ttft_p90_ms = 8100;
      panel.data.totals.ttft_p99_ms = 61000;
      return JSON.stringify(panel);
    });
    rewriteSeries([{
      ttft_avg_ms: [600, 500, 400, 300, 200, 100],
      ttft_p50_ms: [100, 200, 300, 400, 500, 600]
    }]);
    return d.waitUntil('the ' + TTFT + ' tile', function () { return tileByLabel(TTFT); })
      .then(function () {
        var tile = tileByLabel(TTFT);
        var label = tile.querySelector('.kpi-label');
        return {
          labels: Array.prototype.map.call(document.querySelectorAll('#body-now .kpi-label'),
            function (l) { return d.shownText(l); }),
          value: tile.querySelector('.kpi-value').textContent,
          sub: tile.querySelector('.kpi-sub').textContent,
          method_title: label.querySelector('[title]') ? label.querySelector('[title]').title : null,
          label_name: d.accessibleName(label),
          spark: sparkOf(TTFT)
        };
      });
  });

  d.scenario('tiles-cache-write-absent', function () {
    return acrossRounds('Cache traffic', [
      {
        cache_read_billed: [50, 60, 70, 80, 90, 100],
        cache_read_present: [1, 1, 1, 1, 1, 1],
        cache_write_tokens: [10, 20, 0, 0, 30, 40],
        cache_write_present: [1, 1, 0, 0, 1, 1]
      },
      {
        cache_read_billed: [50, 60, 70, 80, 90, 100],
        cache_read_present: [1, 1, 1, 1, 1, 1],
        cache_write_tokens: [0, 0, 0, 0, 0, 0],
        cache_write_present: [0, 0, 0, 0, 0, 0]
      }
    ]);
  });

  // Serve `answers` in turn as the series answer, each as the server built it
  // (the last repeats), and take one `observe()` once each has been drawn.
  function acrossAnswers(answers, label, observe) {
    var served = 0;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      var answer = answers[Math.min(served, answers.length - 1)];
      served += 1;
      return JSON.stringify(answer);
    });
    var out = [];
    var step = d.waitUntil('the ' + label + ' tile', function () { return tileByLabel(label); })
      .then(function () { out.push(observe()); });
    answers.slice(1).forEach(function () {
      step = step.then(function () { return d.waitFor('/status/query', 1); })
        .then(function () { out.push(observe()); });
    });
    return step.then(function () { return out; });
  }

  // The lines under the Requests tile, per answer of
  // `window.routectlRequestAnswers`.
  d.scenario('tiles-requests-line', function () {
    return acrossAnswers(window.routectlRequestAnswers, 'Requests', function () {
      var tile = tileByLabel('Requests');
      var sub = tile.querySelector('.kpi-sub');
      return {
        value: tile.querySelector('.kpi-value').textContent,
        lines: Array.prototype.map.call(sub.children, function (line) {
          return {
            text: d.shownText(line),
            failing: line.classList.contains('neg'),
            top: line.getBoundingClientRect().top,
            in_tile: line.getBoundingClientRect().right <= tile.getBoundingClientRect().right &&
              line.scrollWidth <= Math.ceil(line.getBoundingClientRect().width),
            color: getComputedStyle(line).color
          };
        }),
        note_color: getComputedStyle(sub).color,
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways: document.documentElement.scrollWidth > window.innerWidth
      };
    });
  });

  function notSentLine() {
    return document.querySelector('#body-now .kpi .ended-line.neg');
  }

  // The "not sent" line under the Requests tile: how it is named, what
  // keyboard focus on it shows, the tile's keyboard stops, and the boxes of
  // the tile's parts and of every tile beside the same with the line's text
  // alone.
  d.scenario('tiles-not-sent-hint', function () {
    return acrossAnswers(window.routectlRequestAnswers, 'Requests', function () {
      var tile = tileByLabel('Requests');
      var line = notSentLine();
      var parts = Array.prototype.slice.call(tile.querySelectorAll('.kpi-sub > *, .spark'))
        .concat(Array.prototype.slice.call(document.querySelectorAll('#body-now .kpi')));
      return {
        stops: d.tabStops(tile),
        label: d.metricLabel(line, tile),
        line_height: line.getBoundingClientRect().height /
          parseFloat(getComputedStyle(line).lineHeight),
        boxes: d.boxesWithPlainText(line, parts)
      };
    });
  });

  // The "not sent" line's hint focused once, then read again after each
  // further answer.
  d.scenario('tiles-not-sent-focus', function () {
    var node = null;
    return acrossAnswers(window.routectlRequestAnswers, 'Requests', function () {
      if (!node) {
        node = notSentLine().querySelector('.hint-label') || notSentLine();
        node.closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
        node.focus();
      }
      return { text: d.shownText(notSentLine()), hint: d.hintNow(node) };
    });
  });

  function figureSeen(node) {
    return { text: node.textContent, faint: !!node.querySelector('.mag-zero') };
  }

  // Both cache tiles, per answer of `window.routectlCacheAnswers`: their
  // figures, the line under each, and the lines drawn.
  d.scenario('tiles-cache-reads', function () {
    return acrossAnswers(window.routectlCacheAnswers, 'Cache traffic', function () {
      var traffic = tileByLabel('Cache traffic');
      var hit = tileByLabel('Cache hit');
      var halves = traffic.querySelectorAll('.kpi-halfvalue');
      return {
        read: figureSeen(halves[0]),
        write: figureSeen(halves[1]),
        traffic_note: traffic.querySelector('.kpi-sub').textContent,
        traffic_spark: sparkOf('Cache traffic'),
        hit: figureSeen(hit.querySelector('.kpi-value')),
        hit_note: hit.querySelector('.kpi-sub').textContent,
        hit_spark: sparkOf('Cache hit')
      };
    });
  });

  // A day-wide grid whose third bucket is the busiest. Each bucket starts at
  // noon UTC, so its day of the month is the same in any zone a test runs in
  // from UTC-11 to UTC+11.
  var DAY_MS = 86400000;
  var DAY_GRID_START_MS = Date.UTC(2026, 2, 2, 12);
  d.scenario('tiles-busiest-day', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      var series = panel.data.series;
      series.bucket_ms = DAY_MS;
      series.buckets[0].start_ms = DAY_GRID_START_MS;
      series.buckets = syntheticBuckets(series, { requests: [1, 2, 9, 3, 0, 1] });
      return JSON.stringify(panel);
    });
    return d.waitUntil('the Busiest day tile', function () { return tileByLabel('Busiest day'); })
      .then(function () {
        return d.shownText(tileByLabel('Busiest day').querySelector('.kpi-value'));
      });
  });
})(window.routectlDriver);

// ---- scenarios: the cost tile, the provider card costs, the first run ----
//
// The n-th series answer has the n-th entry of the scenario's `rounds` (the
// last repeats) applied to its totals and groups, so each observation reads
// cost fields the scenario chose rather than whatever the fixture priced.
(function (d) {
  'use strict';

  var COST_TILE = 'Estimated cost';

  function textOr(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  // `round.totals` is merged into the totals; `round.groups[i]` into the
  // i-th group's metrics (cycling, so every group gets one).
  function rewriteCosts(rounds) {
    var served = 0;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      var round = rounds[Math.min(served, rounds.length - 1)];
      served += 1;
      merge(panel.data.totals, round.totals);
      panel.data.groups.forEach(function (g, i) {
        merge(g.metrics, round.groups[i % round.groups.length]);
      });
      return JSON.stringify(panel);
    });
  }

  function merge(into, from) {
    Object.keys(from).forEach(function (k) { into[k] = from[k]; });
  }

  function costTile() {
    var tiles = document.querySelectorAll('#body-now .kpi');
    for (var i = 0; i < tiles.length; i++) {
      if (d.shownText(tiles[i].querySelector('.kpi-label')) === COST_TILE) { return tiles[i]; }
    }
    return null;
  }

  // What one estimated-cost figure shows and says: its visible text, whether
  // it is faint, its hover title and the name a screen reader is handed.
  function costFigureSeen(fig) {
    if (!fig) { return null; }
    return {
      shown: d.shownText(fig),
      faint: fig.classList.contains('mag-zero'),
      title: fig.title || null,
      name: d.accessibleName(fig)
    };
  }

  // The text `aria-describedby` hands a screen reader for `node`.
  function describedBy(node) {
    var ids = (node.getAttribute('aria-describedby') || '').split(' ').filter(Boolean);
    return ids.map(function (id) {
      var target = document.getElementById(id);
      return target ? d.accessibleName(target) : null;
    }).join(' ');
  }

  // The cost tile's label, figure and note, every drawn provider card's
  // figure with how its explanation reaches it, and the earlier cost marks
  // anywhere on Now.
  function costObservation() {
    var tile = costTile();
    if (!tile) { throw new Error('no ' + COST_TILE + ' tile'); }
    var body = document.getElementById('body-now');
    return {
      label: d.metricLabel(tile.querySelector('.kpi-label'), tile),
      tile: costFigureSeen(tile.querySelector('.kpi-value .cost-fig')),
      sub: textOr(tile, '.kpi-sub'),
      sub_name: d.accessibleName(tile.querySelector('.kpi-sub')),
      cards: Array.prototype.map.call(
        body.querySelectorAll('.provcard-scope[aria-pressed]'),
        function (btn) {
          return {
            id: btn.id,
            name: btn.computedName,
            label: textOr(btn, '.provcard-name'),
            facts: textOr(btn, '.provcard-facts'),
            cost: costFigureSeen(btn.querySelector('.provcard-cost .cost-fig')),
            enabled: !btn.disabled,
            described: describedBy(btn),
            shown: d.shownText(btn)
          };
        }),
      old_marks: d.oldCostMarks(body)
    };
  }

  function costAcrossRounds(rounds) {
    rewriteCosts(rounds);
    return d.waitUntil('the cost tile', costTile).then(function () {
      var out = [costObservation()];
      var step = Promise.resolve();
      for (var r = 1; r < rounds.length; r++) {
        step = step.then(function () { return d.waitFor('/status/query', 1); })
          .then(function () { out.push(costObservation()); });
      }
      return step.then(function () { return out; });
    });
  }

  // The rounds of `window.routectlCostRounds` ([{totals, groups}]) as given.
  d.scenario('tiles-cost-rounds', function () {
    return costAcrossRounds(window.routectlCostRounds);
  });

  // One round per row of `window.routectlCostRows` ([{name, metrics}]): the
  // row's cost fields on the totals and on every provider group alike.
  d.scenario('tiles-cost-figure', function () {
    return costAcrossRounds(window.routectlCostRows.map(function (row) {
      return { totals: row.metrics, groups: [row.metrics] };
    }));
  });

  // The tile and cards over `window.routectlCostAnswer`, a bucketed answer as
  // the server built it.
  d.scenario('tiles-cost-answer', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      return panel.data && panel.data.series ? JSON.stringify(window.routectlCostAnswer) : text;
    });
    return d.waitUntil('the cost tile', costTile).then(costObservation);
  });

  // The series answer reports no request in the window, and the ledger's
  // first request at `earliestMs` (null: the ledger holds none).
  function emptyWindow(earliestMs) {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      panel.data.totals.requests = 0;
      panel.data.groups = [];
      panel.data.earliest_ms = earliestMs;
      return JSON.stringify(panel);
    });
  }

  function emptyObservation() {
    var card = document.querySelector('#body-now .card.empty');
    if (!card) { return null; }
    var code = card.querySelector('.empty-baseurl code');
    return {
      title: textOr(card, '.empty-title'),
      body: textOr(card, '.empty-body'),
      facts: card.querySelectorAll('.empty-facts').length,
      base_url: code ? code.textContent : null,
      base_url_label: textOr(card, '.empty-baseurl span'),
      base_url_focusable: code ? code.tabIndex === 0 : false,
      base_url_white_space: code ? getComputedStyle(code).whiteSpace : null
    };
  }

  function emptyAfterSeriesAnswer() {
    return d.waitFor('/status/query', 1)
      .then(function () { return d.waitUntil('the empty state', emptyObservation); });
  }

  d.scenario('tiles-first-run', function () {
    emptyWindow(null);
    return emptyAfterSeriesAnswer();
  });

  // A first request well before any window the page offers.
  var EARLIEST_MS = 86400000;

  d.scenario('tiles-empty-window', function () {
    emptyWindow(EARLIEST_MS);
    return emptyAfterSeriesAnswer();
  });
})(window.routectlDriver);

// ---- scenario: the cache-hit tile's text for each row of the shared table -
//
// The table arrives as `window.routectlCacheHitRows` ([{pct, text}], the
// test sets it from the fixture). Row i is served as the totals'
// `cache_hit_pct` of the series answers delivered after it is chosen, and the
// tile is read once such an answer has landed.
(function (d) {
  'use strict';

  var CACHE_HIT_TILE = 'Cache hit';

  function cacheHitValue() {
    var tiles = document.querySelectorAll('#body-now .kpi');
    for (var i = 0; i < tiles.length; i++) {
      var label = tiles[i].querySelector('.kpi-label');
      if (label && d.shownText(label) === CACHE_HIT_TILE) {
        var value = tiles[i].querySelector('.kpi-value');
        return value ? value.textContent : null;
      }
    }
    return null;
  }

  d.scenario('tiles-cache-hit-rows', function () {
    var rows = window.routectlCacheHitRows;
    if (!rows || !rows.length) { throw new Error('no cache hit rows were set'); }
    var current = 0;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      panel.data.totals.cache_hit_pct = rows[current].pct;
      return JSON.stringify(panel);
    });
    var out = [];
    var step = d.waitUntil('the ' + CACHE_HIT_TILE + ' tile', cacheHitValue);
    rows.forEach(function (_, i) {
      step = step.then(function () {
        current = i;
        return d.waitFor('/status/query', 1);
      }).then(function () {
        out.push({ row: i, text: cacheHitValue() });
      });
    });
    return step.then(function () { return out; });
  });
})(window.routectlDriver);

// ---- scenario: the small line under each Now tile, and the provider row ---
//
// Two series answers in turn, the second with the totals' figures each
// line shows only when it matters set to the value where it should not show
// (no p90, a cache hit share above zero) and the fallback count at zero, so
// each line is read in both forms.
(function (d) {
  'use strict';

  var LINES = [
    { fallback_served: 3, requests: 40, ttft_p90_ms: 900, cache_hit_pct: 0 },
    { fallback_served: 0, requests: 40, ttft_p90_ms: null, cache_hit_pct: 62.5 }
  ];

  function tileLines() {
    var out = {};
    Array.prototype.forEach.call(document.querySelectorAll('#body-now .kpi'), function (tile) {
      out[d.shownText(tile.querySelector('.kpi-label'))] = tile.querySelector('.kpi-sub').textContent;
    });
    return out;
  }

  // The Cache hit label's tooltip and what a screen reader says for it.
  function cacheHitMethod() {
    var labels = Array.prototype.filter.call(document.querySelectorAll('#body-now .kpi-label'),
      function (l) { return d.shownText(l) === 'Cache hit'; });
    var titled = labels[0].querySelector('[title]');
    return { title: titled ? titled.title : null, spoken: d.accessibleName(labels[0]) };
  }

  function providerRow() {
    var head = document.getElementById('overview-provider-all').closest('.ovsection')
      .querySelector('.card-hint');
    return {
      hint: head ? head.textContent : null,
      facts: Array.prototype.map.call(document.querySelectorAll('#body-now .provcard-facts'),
        function (f) { return f.textContent; })
    };
  }

  // How the tiles sit in their grid: each tile's box, the grid's inner box,
  // and the window and text size the page ran at.
  d.scenario('tiles-grid-rows', function () {
    return d.waitUntil('the Now tiles', function () {
      return document.querySelectorAll('#body-now .kpigrid .kpi').length > 0;
    }).then(function () {
      var grid = document.querySelector('#body-now .kpigrid');
      var box = grid.getBoundingClientRect();
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        grid: { left: box.left + grid.clientLeft, right: box.left + grid.clientLeft + grid.clientWidth },
        tiles: Array.prototype.map.call(grid.querySelectorAll('.kpi'), function (tile) {
          var r = tile.getBoundingClientRect();
          return { left: r.left, right: r.right, top: r.top };
        })
      };
    });
  });

  d.scenario('tiles-sub-lines', function () {
    var served = 0;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status/query') { return text; }
      var panel = JSON.parse(text);
      if (!panel.data || !panel.data.series) { return text; }
      var round = LINES[Math.min(served, LINES.length - 1)];
      served += 1;
      Object.keys(round).forEach(function (k) { panel.data.totals[k] = round[k]; });
      return JSON.stringify(panel);
    });
    var out = [];
    return d.waitUntil('the Now tiles', function () {
      return document.querySelectorAll('#body-now .kpi').length > 0 &&
        document.getElementById('overview-provider-all');
    }).then(function () {
      out.push({ tiles: tileLines(), providers: providerRow(), cache_hit: cacheHitMethod() });
      return d.waitFor('/status/query', 1);
    }).then(function () {
      out.push({ tiles: tileLines(), providers: providerRow() });
      return out;
    });
  });
})(window.routectlDriver);

// ---- scenario: the fallback tile across the provider scope and the range --
//
// Each series answer takes its totals from the request it answers, by range
// and provider scope, so a tile left on an earlier scope or range shows
// another pair of figures.
(function (d) {
  'use strict';

  var PROVIDER = 'anthropic';
  var TOTALS = {
    'today': { requests: 100, ok: 100, errors: 0, fallback_served: 0 },
    'today anthropic': { requests: 100, ok: 100, errors: 0, fallback_served: 15 },
    'last24h anthropic': {
      requests: 2, ok: 0, errors: 0, fallback_served: 0, client_disconnect_total: 0, cancelled_total: 2
    },
    'week anthropic': { requests: 0, ok: 0, errors: 0, fallback_served: 0 }
  };

  function serveTotalsByRequest() {
    var inner = window.fetch;
    window.fetch = function (input, init) {
      var url = new URL(String(input), location.href);
      if (url.pathname !== '/status/query') { return inner(input, init); }
      var asked = JSON.parse(init.body);
      var totals = TOTALS[asked.window + (asked.provider ? ' ' + asked.provider : '')];
      return inner(input, init).then(function (resp) {
        return resp.json().then(function (panel) {
          if (totals && panel.data && panel.data.series) {
            Object.keys(totals).forEach(function (k) { panel.data.totals[k] = totals[k]; });
          }
          return new Response(JSON.stringify(panel), {
            status: resp.status, statusText: resp.statusText, headers: resp.headers
          });
        });
      });
    };
  }

  function tile(label) {
    return Array.prototype.filter.call(document.querySelectorAll('#body-now .kpi'), function (t) {
      return d.shownText(t.querySelector('.kpi-label')) === label;
    })[0];
  }

  function tileSeen() {
    var fallback = tile('Served by fallback');
    if (!fallback) { return null; }
    return {
      value: d.shownText(fallback.querySelector('.kpi-value')),
      sub: d.shownText(fallback.querySelector('.kpi-sub')),
      spoken: d.accessibleName(fallback),
      requests_sub: d.shownText(tile('Requests').querySelector('.kpi-sub'))
    };
  }

  function emptySeen() {
    var body = document.getElementById('body-now');
    var title = body.querySelector('.card.empty .empty-title');
    return title ? { empty_title: title.textContent, body: body.textContent } : null;
  }

  function providerCard() {
    return Array.prototype.filter.call(document.querySelectorAll('#body-now .provcard-scope'),
      function (btn) { return btn.querySelector('.provcard-name').textContent === PROVIDER; })[0];
  }

  d.scenario('tiles-fallback-scope', function () {
    var out = {};
    serveTotalsByRequest();
    function readAfter(key, act) {
      act();
      return d.waitFor('/status/query', 1).then(function () { out[key] = tileSeen(); });
    }
    return d.waitFor('/status/query', 1).then(function () {
      return d.waitUntil('the ' + PROVIDER + ' card', providerCard);
    }).then(function () {
      out.today = tileSeen();
      return readAfter('today_scoped', function () { providerCard().click(); });
    }).then(function () {
      return readAfter('last24h_scoped', function () { d.pickWindow('last24h'); });
    }).then(function () {
      d.pickWindow('week');
      return d.waitUntil('the empty state', emptySeen);
    }).then(function (empty) {
      out.week_scoped = empty;
      return out;
    });
  });
})(window.routectlDriver);
