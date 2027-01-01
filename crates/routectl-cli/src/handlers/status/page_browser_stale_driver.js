// What the page says while a read is out or failed: scenarios for
// page_browser_stale_tests.rs.
//
// A fetch layer over the driver's own answers every QUERY, the aggregate, or
// both, the way `faults` says, until the scenario clears it.
(function (d) {
  'use strict';

  var inner = window.fetch;
  var faults = { query: null, status: null, panels: null };
  var queryAnswers = 0;
  // Page time: longer than the slowest backoff step plus one read.
  var LIMIT_MS = 60000;

  var PARTS = {
    now: {
      section: '#body-now [data-source="query_series"]',
      figures: ['#body-now .provgrid', '#body-now .kpigrid'],
      placed: ['#body-now .provgrid', '#body-now .kpigrid', '#body-now [data-source="accounts"]']
    },
    traffic: {
      section: '#body-traffic [data-source="query"]',
      figures: ['#traffic-groups'],
      placed: ['#usage-groupby-kmodel', '#usage-groupby-kprovider', '#traffic-groups']
    }
  };

  function query(sel) { return document.querySelector(sel); }
  function textOf(sel) { var n = query(sel); return n ? n.textContent : null; }

  function answerAs(fault, resp) {
    if (fault === 'unreachable') { throw new TypeError('Failed to fetch'); }
    if (fault === 'overloaded') { return new Response('', { status: 503 }); }
    return resp.json().then(function (json) {
      var body = { schema_version: json.schema_version, as_of: null, data: null };
      if (fault === 'busy') { body.unavailable = 'db_busy'; }
      return new Response(JSON.stringify(body), { status: 200, headers: resp.headers });
    });
  }

  window.fetch = function (input, init) {
    var isQuery = !!init && init.method === 'QUERY';
    var isStatus = new URL(String(input), location.href).pathname === '/status';
    return inner(input, init).then(function (resp) {
      if (isQuery) { queryAnswers += 1; }
      var fault = isQuery ? faults.query : (isStatus ? faults.status : null);
      if (fault) { return answerAs(fault, resp); }
      if (!isStatus || !faults.panels) { return resp; }
      return resp.json().then(function (json) {
        faults.panels.forEach(function (name) {
          var env = json.panels[name];
          json.panels[name] = { schema_version: env.schema_version, as_of: env.as_of,
            unavailable: 'read_failed' };
        });
        return new Response(JSON.stringify(json), { status: 200, headers: resp.headers });
      });
    });
  };

  // A pane fades in and slides up. Headless Chrome may render no frame of
  // that before the first reading, so it is ended here rather than awaited.
  function endPaneEntrance(view) {
    document.getElementById('pane-' + view).getAnimations().forEach(function (a) { a.finish(); });
  }

  function shownOpacity(node) {
    var shown = 1;
    for (var n = node; n; n = n.parentElement) { shown *= parseFloat(getComputedStyle(n).opacity); }
    return shown;
  }

  var canvas = document.createElement('canvas').getContext('2d', { willReadFrequently: true });

  function luminance() {
    var px = canvas.getImageData(0, 0, 1, 1).data;
    var part = [px[0], px[1], px[2]].map(function (n) {
      var c = n / 255;
      return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * part[0] + 0.7152 * part[1] + 0.0722 * part[2] + 0.05;
  }

  function paint(color, alpha) {
    canvas.globalAlpha = alpha;
    canvas.fillStyle = color;
    canvas.fillRect(0, 0, 1, 1);
  }

  // The WCAG contrast of `node`'s text as drawn: its color over every
  // background under it, each with the opacity it is shown at.
  function drawnContrast(node) {
    var chain = [];
    for (var n = node; n; n = n.parentElement) { chain.unshift(n); }
    paint('#fff', 1);
    chain.forEach(function (n) { paint(getComputedStyle(n).backgroundColor, shownOpacity(n)); });
    var behind = luminance();
    paint(getComputedStyle(node).color, shownOpacity(node));
    var text = luminance();
    return Math.max(text, behind) / Math.min(text, behind);
  }

  function places(view) {
    var out = {};
    PARTS[view].placed.forEach(function (sel) {
      var node = query(sel);
      var box = node ? node.getBoundingClientRect() : null;
      out[sel] = box ? { left: box.left, top: box.top } : null;
    });
    return out;
  }

  function reading(view) {
    endPaneEntrance(view);
    var parts = PARTS[view];
    var section = query(parts.section);
    var head = section.querySelector('.card-head');
    var hint = head ? head.querySelector('.card-hint') : null;
    return {
      said: document.getElementById('pane-' + view).textContent.match(/Stale: last success at \d\d:\d\d/g) || [],
      hint: hint ? hint.textContent : null,
      hint_contrast: hint ? drawnContrast(hint) : null,
      hint_hidden: !!hint && !!hint.closest('[hidden], [aria-hidden="true"]'),
      status: textOf('#status-' + view),
      card: textOf(parts.section + ' .unavailable-msg'),
      stale: section.classList.contains('section--stale'),
      figure_opacity: parts.figures.map(function (sel) {
        return query(sel) ? shownOpacity(query(sel)) : null;
      }),
      places: places(view)
    };
  }

  function figuresShown(view) {
    return PARTS[view].figures.every(function (sel) { return !!query(sel); });
  }

  function isStale(view) {
    var section = query(PARTS[view].section);
    return !!section && section.classList.contains('section--stale');
  }

  function whenCurrent(view) {
    return d.waitUntil('current figures on ' + view, function () {
      return figuresShown(view) && !isStale(view);
    }, LIMIT_MS);
  }

  function whenStale(view) {
    return d.waitUntil('stale figures on ' + view, function () { return isStale(view); }, LIMIT_MS);
  }

  // ---- one usage query fails while everything else answers ---------------

  Object.keys(PARTS).forEach(function (view) {
    ['busy', 'overloaded', 'unreachable'].forEach(function (fault) {
      d.scenario('stale-' + fault + '-' + view, function () {
        var out = {};
        return whenCurrent(view).then(function () {
          out.before = reading(view);
          faults.query = fault;
          return whenStale(view);
        }).then(function () {
          out.during = reading(view);
          faults.query = null;
          return whenCurrent(view);
        }).then(function () {
          out.after = reading(view);
          return out;
        });
      });
    });
  });

  // Traffic's read stays busy until its card, then gets no answer, then an
  // answer the page cannot read.
  d.scenario('stale-past-the-figures', function () {
    var out = {};
    function cardWith(words) {
      return d.waitUntil('a card with ' + words, function () {
        return (textOf(PARTS.traffic.section + ' .unavailable-msg') || '').indexOf(words) >= 0;
      }, LIMIT_MS).then(function () { return reading('traffic'); });
    }
    return whenCurrent('traffic').then(function () {
      out.before = reading('traffic');
      faults.query = 'busy';
      return cardWith('busy');
    }).then(function (r) {
      out.busy = r;
      faults.query = 'unreachable';
      return cardWith('transport failure');
    }).then(function (r) {
      out.unreachable = r;
      faults.query = 'malformed';
      return cardWith('invalid_payload');
    }).then(function (r) {
      out.malformed = r;
      return out;
    });
  });

  // ---- nothing answers ---------------------------------------------------

  function allDown() {
    faults.query = 'unreachable';
    faults.status = 'unreachable';
    return d.waitUntil('the strip to say so', function () {
      return (textOf('#verdict-note') || '').indexOf('cannot be reached') >= 0;
    }, LIMIT_MS);
  }

  Object.keys(PARTS).forEach(function (view) {
    d.scenario('stale-outage-' + view, function () {
      return whenCurrent(view).then(allDown).then(function () { return whenStale(view); })
        .then(function () { return d.sleep(500); })
        .then(function () { return reading(view); });
    });
  });

  // Now's figures are three minutes older than the outage: the page was on
  // Traffic in between.
  d.scenario('stale-older-than-the-outage', function () {
    return whenCurrent('now').then(function () {
      document.getElementById('tab-traffic').click();
      return d.sleep(180000);
    }).then(allDown).then(function () {
      document.getElementById('tab-now').click();
      return d.sleep(500);
    }).then(function () { return reading('now'); });
  });

  // ---- a scope picked while the database is busy -------------------------

  function strip() {
    var reset = document.getElementById('overview-scope-reset');
    if (!reset) { return null; }
    var head = reset.closest('.card-head');
    var hint = head.querySelector('.card-hint');
    return {
      title: head.querySelector('.card-title').textContent,
      reset: reset.textContent,
      reset_left: reset.getBoundingClientRect().left,
      hint: hint ? hint.textContent : null,
      loading: !!query(PARTS.now.section + ' .skeleton'),
      card: !!query(PARTS.now.section + ' .unavailable-msg')
    };
  }

  d.scenario('stale-scope-waits', function () {
    var out = {};
    var answersAtPick = 0;
    return whenCurrent('now').then(function () {
      faults.query = 'busy';
      answersAtPick = queryAnswers;
      document.querySelector('#body-now .provcard:not(.provcard--all) .provcard-scope').click();
      return d.sleep(50);
    }).then(function () {
      out.picked = strip();
      return d.waitUntil('six busy answers', function () {
        return queryAnswers >= answersAtPick + 6;
      }, LIMIT_MS);
    }).then(function () {
      out.waiting = strip();
      faults.query = 'overloaded';
      return d.waitUntil('the failed read', function () { return strip() && strip().card; }, LIMIT_MS);
    }).then(function () {
      out.ended = strip();
      faults.query = null;
      return whenCurrent('now');
    }).then(function () {
      out.answered = strip();
      return out;
    });
  });

  // ---- the technical code of a failed read -------------------------------

  d.scenario('stale-code-lines', function () {
    faults.panels = ['attention', 'doctor', 'models'];
    function lines() { return document.querySelectorAll('#body-doctor .unavailable-code'); }
    return d.waitUntil('three failed reads', function () { return lines().length >= 3; }, LIMIT_MS)
      .then(function () {
        endPaneEntrance('doctor');
        return Array.prototype.map.call(lines(), function (line) {
          return { text: line.textContent, in_card: !!line.closest('#doctor-report'),
            contrast: drawnContrast(line) };
        });
      });
  });
})(window.routectlDriver);
