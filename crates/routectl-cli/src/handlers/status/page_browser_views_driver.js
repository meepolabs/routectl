// ---- scenarios: the six views and the hash that opens them ---------------
//
// Test-only snippet injected after page_browser_driver.js. Each scenario
// waits until the active view's body holds no loading skeleton, then reports
// what it shows: the hash after the page canonicalized it, the selected tab,
// the visible panes, the section titles, how many error cards the body
// carries, and the window picker's state.
(function (d) {
  'use strict';

  function activeView() {
    var tab = document.querySelector('#tabbar [aria-selected="true"]');
    return tab ? tab.getAttribute('data-tab') : null;
  }

  function settled() {
    var view = activeView();
    var body = view && document.getElementById('body-' + view);
    return !!body && body.childElementCount > 0 && !body.querySelector('.skeleton');
  }

  function texts(nodes) {
    return Array.prototype.map.call(nodes, function (n) { return n.textContent.trim(); });
  }

  function pickerState() {
    var group = document.getElementById('windowsel');
    var pressed = group.querySelector('button[aria-pressed="true"]');
    var trigger = document.getElementById('range-trigger');
    return {
      windowless: group.getAttribute('data-windowless'),
      disabled: Array.prototype.map.call(group.querySelectorAll('button'), function (b) {
        return b.disabled;
      }),
      pressed: pressed ? pressed.getAttribute('data-window') : null,
      trigger_windowless: trigger.getAttribute('data-windowless'),
      trigger_disabled: trigger.disabled,
      trigger_text: document.getElementById('range-trigger-text').textContent,
      group_title: group.title,
      slot: document.getElementById('range-slot').textContent
    };
  }

  function viewReport() {
    var view = activeView();
    var body = document.getElementById('body-' + view);
    var panes = document.querySelectorAll('main > section.pane');
    return {
      hash: location.hash,
      view: view,
      visible_panes: Array.prototype.filter.call(panes, function (p) { return !p.hidden; })
        .map(function (p) { return p.id; }),
      titles: texts(body.querySelectorAll('.card-title')),
      error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length,
      text_length: body.textContent.trim().length,
      picker: pickerState()
    };
  }

  function settledReport() {
    return d.waitUntil('the active view to settle', settled).then(viewReport);
  }

  d.scenario('view-content', settledReport);

  // Each picker button as it reads: its pressed state and the computed
  // marks the pressed rule paints. The fill is transitioned, so running
  // transitions are finished first and the look read is the settled one.
  function pickerLook() {
    var buttons = document.querySelectorAll('#windowsel button');
    return Array.prototype.map.call(buttons, function (b) {
      b.getAnimations().forEach(function (a) { a.finish(); });
      var style = getComputedStyle(b);
      return {
        window: b.getAttribute('data-window'),
        pressed: b.getAttribute('aria-pressed'),
        shadow: style.boxShadow,
        background: style.backgroundColor
      };
    });
  }

  function openView(id) {
    document.getElementById('tab-' + id).click();
    return d.waitUntil('the ' + id + ' view to open', function () {
      return activeView() === id && settled();
    });
  }

  // Week picked on Traffic, then Models, then Traffic again.
  d.scenario('view-range-across-windowless', function () {
    var out = {};
    return d.waitUntil('the active view to settle', settled).then(function () {
      d.pickWindow('week');
      return d.waitUntil('week to be pressed', function () {
        return pickerState().pressed === 'week' && settled();
      });
    }).then(function () {
      out.traffic = pickerLook();
      return openView('models');
    }).then(function () {
      out.models = pickerLook();
      out.models_picker = pickerState();
      return openView('traffic');
    }).then(function () {
      out.back = pickerLook();
      out.back_hash = location.hash;
      return out;
    });
  });

  // The positive control for the error-card count: every QUERY answers an
  // envelope with no schema version, so the one section that reads it must
  // show its card.
  d.scenario('view-content-query-broken', function () {
    var inner = window.fetch;
    window.fetch = function (input, init) {
      var url = new URL(String(input), location.href);
      return inner(input, init).then(function (resp) {
        if (url.pathname !== '/status/query') { return resp; }
        return new Response('{}', {
          status: 200,
          headers: { 'Content-Type': 'application/json' }
        });
      });
    };
    return settledReport();
  });

  // ---- the one clock and duration wording ----------------------------------

  function textOf(selector) {
    var node = document.querySelector(selector);
    return node ? node.textContent : null;
  }

  // Set the page's clock to start at `startMs` and run on with the browser's
  // own (virtual) time from there. Every `Date` the page makes after this
  // call reads the moved clock; one made from an instant is unchanged.
  function startClockAt(startMs) {
    var RealDate = Date;
    var offset = startMs - RealDate.now();
    function MovedDate() {
      if (!(this instanceof MovedDate)) { return new RealDate(MovedDate.now()).toString(); }
      if (arguments.length === 0) { return new RealDate(MovedDate.now()); }
      var args = [null].concat(Array.prototype.slice.call(arguments));
      return new (Function.prototype.bind.apply(RealDate, args))();
    }
    MovedDate.now = function () { return RealDate.now() + offset; };
    MovedDate.parse = RealDate.parse;
    MovedDate.UTC = RealDate.UTC;
    MovedDate.prototype = RealDate.prototype;
    window.Date = MovedDate;
  }

  // The test's fixed page clock: Wednesday 18 Nov 2026, 14:30 in the
  // harness's time zone (UTC+05:30).
  var TIMES_CLOCK_START_MS = Date.UTC(2026, 10, 18, 9, 0);

  // Every panel stamped at the page's own clock, which starts at a fixed
  // instant, so the poll label reads an age in seconds; the labelled seat's
  // stale window last read 12 minutes before its panel's stamp. Once
  // `failing` is set the aggregate answers as an unreachable daemon does,
  // and the Now status line names the time of the last answer the page took.
  d.scenario('view-times', function () {
    startClockAt(TIMES_CLOCK_START_MS);
    var failing = false;
    var inner = window.fetch;
    window.fetch = function (input, init) {
      var url = new URL(String(input), location.href);
      if (failing && url.pathname === '/status') {
        return Promise.reject(new TypeError('Failed to fetch'));
      }
      return inner(input, init);
    };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var now = Date.now();
      Object.keys(agg.panels).forEach(function (k) {
        agg.panels[k].as_of = new Date(now).toISOString();
      });
      agg.panels.accounts.data.accounts.forEach(function (row) {
        if (row.account !== 'anthropic#a') { return; }
        row.windows[1].stale = true;
        row.windows[1].observed_at_ms = now - 12 * 60000;
      });
      return JSON.stringify(agg);
    });
    var out = {};
    return d.waitUntil('the stale glance age', function () {
      return settled() && document.querySelector('#body-now .glance-meter-age');
    }).then(function () {
      out.glance_age = textOf('#body-now .glance-meter-age');
      return d.sleep(3000);
    }).then(function () {
      out.poll = textOf('#poll-label');
      failing = true;
      return d.waitUntil('a not-current Now status line', function () {
        return textOf('#status-now');
      });
    }).then(function () {
      out.status = textOf('#status-now');
      out.clock_moved_ms = Date.now() - TIMES_CLOCK_START_MS;
      return out;
    });
  });

  // The page's clock text, and a window's reset text, for each of the
  // test's fixed instants, once the page has drawn an answer; the test
  // patches the page to publish both and the inputs. A missing `now` is
  // NaN, as a panel with no readable stamp gives it.
  d.scenario('view-clock-text', function () {
    return d.waitFor('/status', 1).then(function () {
      return window.routectlClockInputs.map(function (row) {
        var now = row[1] === null ? NaN : row[1];
        return {
          clock: window.routectlClockText(row[0], now),
          reset: window.routectlWindowResetText('yes', row[0], now)
        };
      });
    });
  });
})(window.routectlDriver);
