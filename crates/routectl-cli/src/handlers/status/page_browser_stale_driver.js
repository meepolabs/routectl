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
      if (fault === 'unreadable') { body.unavailable = 'db_unavailable'; }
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

  // A box's text and border color and its background, null for no box; `inkAs`
  // reads the same of a probe painted in two custom properties.
  function inkOf(node) {
    if (!node) { return null; }
    var cs = getComputedStyle(node);
    return [cs.color, cs.borderTopColor, cs.backgroundColor];
  }

  function inkAs(fg, bg) {
    var probe = document.createElement('div');
    probe.style.cssText = 'border: 1px solid var(' + fg + '); color: var(' + fg +
      '); background: var(' + bg + ')';
    document.body.appendChild(probe);
    var ink = inkOf(probe);
    probe.remove();
    return ink;
  }

  // The busy message of `section`: its words, look and place. Null for none.
  function messageSeen(section, figures) {
    var node = section.querySelector('.busy-msg');
    if (!node) { return null; }
    var box = node.getBoundingClientRect();
    var head = section.querySelector('.card-head').getBoundingClientRect();
    var under = query(figures);
    return {
      text: node.textContent,
      title: node.title,
      count: document.querySelectorAll('.busy-msg').length,
      ink: inkOf(node),
      amber: inkAs('--pill-warn-fg', '--pill-warn-bg'),
      contrast: drawnContrast(node),
      opacity: shownOpacity(node),
      under_head: box.top >= head.bottom,
      over_figures: under ? box.bottom <= under.getBoundingClientRect().top : null
    };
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
      card_ink: inkOf(query(parts.section + ' .unavailable-msg')),
      message: messageSeen(section, parts.figures[0]),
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

  // Traffic's database cannot be read, then its read gets no answer, then an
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
      faults.query = 'unreadable';
      return cardWith('db_unavailable');
    }).then(function (r) {
      out.unreadable = r;
      out.red = inkAs('--pill-err-fg', '--pill-err-bg');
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

  // ---- a database that stays busy past the limit -------------------------

  function hasMessage(view) { return !!query(PARTS[view].section + ' .busy-msg'); }

  function whenMessage(view) {
    return d.waitUntil('the busy message on ' + view, function () { return hasMessage(view); }, LIMIT_MS);
  }

  // From figures to the message, to a lost connection, to the message again
  // and to an answer. `same_figures` is whether the figures are the nodes
  // they were at the start.
  Object.keys(PARTS).forEach(function (view) {
    d.scenario('stale-message-' + view, function () {
      var out = {};
      var first = null;
      function seen() {
        var r = reading(view);
        r.same_figures = query(PARTS[view].figures[0]) === first;
        return r;
      }
      return whenCurrent(view).then(function () {
        first = query(PARTS[view].figures[0]);
        out.before = seen();
        faults.query = 'busy';
        return whenStale(view);
      }).then(function () {
        out.stale = seen();
        return whenMessage(view);
      }).then(function () {
        out.message = seen();
        faults.query = 'unreachable';
        return d.waitUntil('the message to go', function () { return !hasMessage(view); }, LIMIT_MS);
      }).then(function () {
        out.unreachable = seen();
        faults.query = 'busy';
        return whenMessage(view);
      }).then(function () {
        out.again = seen();
        faults.query = null;
        return whenCurrent(view);
      }).then(function () {
        out.after = seen();
        return out;
      });
    });

    // No figures: none yet, then none left after a failure that took them.
    d.scenario('stale-message-alone-' + view, function () {
      var out = {};
      faults.query = 'busy';
      return whenMessage(view).then(function () {
        out.never_read = reading(view);
        faults.query = null;
        return whenCurrent(view);
      }).then(function () {
        faults.query = 'unreadable';
        return d.waitUntil('the failed read', function () {
          return query(PARTS[view].section + ' .unavailable-msg');
        }, LIMIT_MS);
      }).then(function () {
        faults.query = 'busy';
        return whenMessage(view);
      }).then(function () {
        out.read_before = reading(view);
        return out;
      });
    });
  });

  // Away from Traffic and back while its message is up, over figures and
  // then without any: what Traffic shows on return, before any limit passes.
  d.scenario('stale-message-left', function () {
    var out = {};
    function awayAndBack() {
      document.getElementById('tab-doctor').click();
      return d.sleep(200).then(function () {
        document.getElementById('tab-traffic').click();
        return d.sleep(200);
      }).then(function () {
        var r = reading('traffic');
        r.loading = !!query(PARTS.traffic.section + ' .skeleton');
        return r;
      });
    }
    return whenCurrent('traffic').then(function () {
      faults.query = 'busy';
      return whenMessage('traffic');
    }).then(awayAndBack).then(function (r) {
      out.with_figures = r;
      faults.query = 'unreadable';
      return d.waitUntil('the failed read', function () {
        return query(PARTS.traffic.section + ' .unavailable-msg');
      }, LIMIT_MS);
    }).then(function () {
      faults.query = 'busy';
      return whenMessage('traffic');
    }).then(awayAndBack).then(function (r) {
      out.without_figures = r;
      return out;
    });
  });

  // ---- Accounts and Models, which draw a usage query without a section ----

  // Each account's traffic cells, in the order drawn.
  function trafficRows() {
    return Array.prototype.map.call(document.querySelectorAll('#body-accounts td.acct-traffic'), function (first) {
      var cells = Array.prototype.slice.call(first.parentElement.querySelectorAll('.acct-traffic, .acct-cost'));
      var box = first.getBoundingClientRect();
      var hidden = [];
      var inner = [];
      cells.forEach(function (cell) {
        Array.prototype.forEach.call(cell.querySelectorAll('.sr-only'), function (n) {
          if (/Stale/.test(n.textContent)) { hidden.push(n.textContent); }
        });
        Array.prototype.forEach.call(cell.querySelectorAll('[title]'), function (n) { inner.push(n.title); });
      });
      return {
        shown: cells.map(d.shownText),
        titles: cells.map(function (cell) { return cell.title; }),
        greyed: cells.map(function (cell) { return cell.classList.contains('acct-traffic--stale'); }),
        hidden: hidden,
        inner_titles: inner,
        box: { left: box.left, top: box.top, width: box.width, height: box.height }
      };
    });
  }

  function accountsSeen() {
    endPaneEntrance('accounts');
    return { rows: trafficRows(), status: textOf('#status-accounts'),
      messages: document.querySelectorAll('#body-accounts .busy-msg').length };
  }

  function cellsGreyed(isGreyed) {
    return d.waitUntil('the traffic cells to change', function () {
      var rows = trafficRows();
      return rows.length && !!query('#body-accounts .acct-traffic-req') &&
        rows.every(function (r) { return r.greyed[0] === isGreyed; });
    }, LIMIT_MS);
  }

  d.scenario('stale-accounts', function () {
    var out = {};
    return cellsGreyed(false).then(function () {
      out.before = accountsSeen();
      faults.query = 'busy';
      return d.sleep(25000);
    }).then(function () {
      out.busy = accountsSeen();
      faults.query = null;
      return cellsGreyed(false);
    }).then(function () {
      out.after = accountsSeen();
      faults.query = 'overloaded';
      return cellsGreyed(true);
    }).then(function () {
      out.overloaded = accountsSeen();
      return out;
    });
  });

  d.scenario('stale-accounts-outage', function () {
    return cellsGreyed(false).then(allDown).then(function () { return cellsGreyed(true); })
      .then(function () { return d.sleep(500); })
      .then(accountsSeen);
  });

  d.scenario('stale-models', function () {
    var out = {};
    function folded() { return textOf('#models-unused'); }
    return d.waitUntil('the folded models', folded, LIMIT_MS).then(function () {
      out.before = folded();
      faults.query = 'busy';
      return d.sleep(25000);
    }).then(function () {
      out.busy = folded();
      out.messages = document.querySelectorAll('#body-models .busy-msg, #body-models .unavailable-msg').length;
      out.query_answers = queryAnswers;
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

  // Move the page's clock to `second` of a minute; it runs on from there.
  function setClockSecond(second) {
    var RealDate = Date;
    var offset = second * 1000 - RealDate.now() % 60000;
    window.Date = class extends RealDate {
      constructor() {
        if (arguments.length) { super(...arguments); } else { super(RealDate.now() + offset); }
      }
      static now() { return RealDate.now() + offset; }
    };
  }

  // A usage read busy for 30 s, then nothing answers: the two last good reads
  // lie that far apart, in one clock minute or in two.
  [['one', 5], ['two', 45]].forEach(function (row) {
    d.scenario('stale-' + row[0] + '-minute-now', function () {
      setClockSecond(row[1]);
      return whenCurrent('now').then(function () {
        faults.query = 'busy';
        return d.sleep(30000);
      }).then(allDown).then(function () { return d.sleep(500); })
        .then(function () { return reading('now'); });
    });

    d.scenario('stale-' + row[0] + '-minute-accounts', function () {
      setClockSecond(row[1]);
      return cellsGreyed(false).then(function () {
        faults.query = 'busy';
        return d.sleep(30000);
      }).then(allDown).then(function () { return d.sleep(500); })
        .then(accountsSeen);
    });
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
