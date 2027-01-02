// ---- scenarios: what the page shows across polls of a live server -----------
//
// Test-only snippet for page_browser_order_tests.rs, injected after
// page_browser_driver.js. The page is served by the real status routes; the
// test changes and holds the daemon between the page's own polls. The
// scenario observes what an operator sees after each of the first
// `window.routectlOrderPolls` /status answers (default 3), and records the
// attention panel each answer carried, read from the answer as the page
// received it (never rewritten). `window.routectlOrderFail`, when set, lists
// the zero-based /status answers to fail the way an unreachable daemon does.
(function (d) {
  'use strict';

  var SECTION = '#body-now [data-source="attention"]';
  var served = [];
  var failing = window.routectlOrderFail || [];

  var inner = window.fetch;
  var answered = 0;
  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    if (url.pathname !== '/status') { return inner(input, init); }
    return inner(input, init).then(function (resp) {
      return resp.clone().text().then(function (text) {
        var n = answered;
        answered += 1;
        if (failing.indexOf(n) >= 0) {
          served.push({ failed: true });
          throw new TypeError('Failed to fetch');
        }
        served.push(servedAttention(JSON.parse(text)));
        return resp;
      });
    });
  };

  // The attention panel of one answer, as the server built it.
  function servedAttention(agg) {
    var panel = agg.panels.attention;
    var data = panel.data || {};
    return {
      failed: false,
      as_of: panel.as_of,
      coverage: data.coverage ? data.coverage.doctor : null,
      verdict: data.verdict || null,
      counts: data.counts || null,
      items: (data.items || []).map(function (item) {
        return { key: item.key, state: item.state, kind: item.kind };
      })
    };
  }

  function faviconFill() {
    var href = document.getElementById('favicon').getAttribute('href');
    var m = /fill='%23([0-9a-f]{6})'/.exec(href);
    return m ? m[1] : href;
  }

  function shown(id) {
    var node = document.getElementById(id);
    return node && !node.hidden ? node.textContent : null;
  }

  // What the operator sees on Now: the attention list, its head count, the
  // all-clear line, the verdict strip, the Now badge, the favicon, the poll
  // indicator and Now's status line; and from the Doctor tab, its badge and
  // whether its doctor section shows an unavailable card.
  function observe() {
    var section = document.querySelector(SECTION);
    var rows = section ? Array.prototype.slice.call(section.querySelectorAll('.attn-item')) : [];
    var badge = document.getElementById('badge-now');
    var clear = section ? section.querySelector('.attn-clear') : null;
    var counts = section ? section.querySelector('.attn-counts') : null;
    return {
      rows: rows.map(function (row) {
        return {
          id: row.id,
          recovered: row.classList.contains('attn-item--recovered'),
          text: row.textContent.replace(/\s+/g, ' ').trim()
        };
      }),
      head_count: counts ? counts.textContent.replace(/\s+/g, ' ').trim() : null,
      clear: clear ? clear.textContent : null,
      verdict_word: shown('verdict-state'),
      verdict_text: document.getElementById('verdict-text').textContent,
      verdict_note: shown('verdict-note'),
      badge: badge.hidden ? null : badge.textContent,
      favicon: faviconFill(),
      poll: document.getElementById('poll-label').textContent,
      now_status: shown('status-now'),
      doctor_badge: document.getElementById('badge-doctor').hidden
        ? null : document.getElementById('badge-doctor').textContent,
      doctor_unavailable_card:
        !!document.querySelector('#body-doctor [data-source="doctor"] .unavailable-msg')
    };
  }

  d.scenario('order-polls', function () {
    var polls = window.routectlOrderPolls || 3;
    var seen = [];
    var step = Promise.resolve();
    for (var i = 0; i < polls; i++) {
      step = step.then(function () {
        var target = seen.length + 1;
        return d.waitUntil(target + ' /status answers', function () {
          return answered >= target;
        });
      }).then(function () { seen.push(observe()); });
    }
    return step.then(function () { return { seen: seen, served: served }; });
  });
})(window.routectlDriver);
