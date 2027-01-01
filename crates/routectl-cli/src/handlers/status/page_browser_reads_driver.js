// Who may ask the usage database, and when: scenarios for
// page_browser_reads_tests.rs.
//
// A fetch layer over the driver's own. Every usage read is logged from its
// issue to its end as the page sees it (an answer, a failure or its own
// abort), so a scenario knows how many are out at once. A held read answers
// when the scenario says so, even after the page aborted it. Times are
// performance.now(), since some scenarios move the system clock.
(function (d) {
  'use strict';

  var inner = window.fetch;
  // Longer than three failed status rounds and the busy limit after them.
  var LIMIT_MS = 200000;
  var HOUR_MS = 3600000;
  var reads = [];
  var mostOut = 0;
  // How the next answers go: 'good', 'busy', 'fails', 'refused', 'forbidden'
  // or, for a usage read, 'held'; 'hangs' ends only when the page aborts.
  var mode = { read: 'good', status: 'good', problems: 'good' };
  var failedRounds = 0;
  var goodRoundAt = null;          // when the last good round was handed over
  var problemReads = [];

  var SECTIONS = {
    now: '#body-now [data-source="query_series"]',
    traffic: '#body-traffic [data-source="query"]'
  };
  var FIGURES = { now: '#body-now .provgrid', traffic: '#traffic-groups' };

  function byId(id) { return document.getElementById(id); }

  function countOut() {
    return reads.filter(function (r) { return r.ended_at === null; }).length;
  }

  function end(read) { if (read.ended_at === null) { read.ended_at = performance.now(); } }

  function untilAborted(signal) {
    return new Promise(function (resolve, reject) {
      function stop() { reject(new DOMException('The operation was aborted.', 'AbortError')); }
      if (signal.aborted) { stop(); return; }
      signal.addEventListener('abort', stop);
    });
  }

  function answerAs(how, text, resp) {
    if (how === 'fails') { throw new TypeError('Failed to fetch'); }
    if (how === 'refused') { return new Response('', { status: 400 }); }
    if (how === 'forbidden') { return new Response('', { status: 403 }); }
    var body = text;
    if (how === 'busy') {
      body = JSON.stringify({ schema_version: JSON.parse(text).schema_version, as_of: null,
        data: null, unavailable: 'db_busy' });
    }
    return new Response(body, { status: resp.status, headers: resp.headers });
  }

  function usageRead(input, init) {
    var body = JSON.parse(init.body);
    var how = mode.read;
    var read = {
      window: body.window, group: body.group_by, provider: body.provider || null,
      bucketed: !!body.bucket, at: performance.now(), ended_at: null, aborted: false, requests: null
    };
    reads.push(read);
    init.signal.addEventListener('abort', function () {
      if (read.ended_at === null) { read.aborted = true; }
      end(read);
    });
    mostOut = Math.max(mostOut, countOut());
    var held = new Promise(function (resolve) { read.answer = resolve; });
    return inner(input, { method: init.method, headers: init.headers, body: init.body })
      .then(function (resp) {
        return resp.text().then(function (text) {
          read.requests = JSON.parse(text).data.totals.requests;
          read.is_ready = true;
          if (how === 'hangs') { return untilAborted(init.signal); }
          return (how === 'held' ? held : Promise.resolve(how)).then(function (as) {
            end(read);
            return answerAs(as, text, resp);
          });
        });
      });
  }

  window.fetch = function (input, init) {
    if (init && init.method === 'QUERY') { return usageRead(input, init); }
    var path = new URL(String(input), location.href).pathname;
    if (path === '/status/problems') {
      problemReads.push(performance.now());
      if (mode.problems === 'fails') { return Promise.reject(new TypeError('Failed to fetch')); }
    }
    if (path === '/status' && mode.status !== 'good') {
      failedRounds += 1;
      return mode.status === 'hangs' ? untilAborted(init.signal)
        : Promise.reject(new TypeError('Failed to fetch'));
    }
    if (path === '/status') {
      return inner(input, init).then(function (resp) { goodRoundAt = performance.now(); return resp; });
    }
    return inner(input, init);
  };

  // d.waitUntil without its settling time, for a scenario that reads clocks.
  function until(label, test) {
    return new Promise(function (resolve, reject) {
      var left = LIMIT_MS;
      (function poll() {
        var value = test();
        if (value) { resolve(value); return; }
        if (left <= 0) { reject(new Error('waited for ' + label)); return; }
        left -= 10;
        setTimeout(poll, 10);
      })();
    });
  }

  // The same for something a broken page never does: gives up after `ms`.
  function within(ms, test) {
    var by = performance.now() + ms;
    return until('a moment', function () { return test() || performance.now() > by; });
  }

  function logged(from) {
    return reads.slice(from).map(function (r) {
      return { window: r.window, group: r.group, provider: r.provider, bucketed: r.bucketed,
        at: r.at, aborted: r.aborted };
    });
  }

  function lastRead() { return reads[reads.length - 1]; }

  // ---- what the page shows -------------------------------------------------

  function section(view) { return document.querySelector(SECTIONS[view]); }

  function shown(view) {
    var node = section(view);
    var figures = document.querySelector(FIGURES[view]);
    var message = node ? node.querySelector('.busy-msg') : null;
    var card = node ? node.querySelector('.unavailable-msg') : null;
    return {
      message: !!message,
      card: card ? card.textContent : null,
      loading: !!node && !!node.querySelector('.skeleton'),
      stale: !!node && node.classList.contains('section--stale'),
      figures: figures ? figuresText(node) : null,
      top: figures ? figures.getBoundingClientRect().top : null
    };
  }

  // The section's text without its head's hint and the busy message.
  function figuresText(node) {
    var copy = node.cloneNode(true);
    copy.querySelectorAll('.card-hint, .busy-msg').forEach(function (n) { n.remove(); });
    return copy.textContent;
  }

  function current(view) {
    var now = shown(view);
    return now.figures !== null && !now.stale;
  }

  function endEntrance(view) {
    byId('pane-' + view).getAnimations().forEach(function (a) { a.finish(); });
  }

  // Every distinct state of `view`'s section that `pick` tells apart, from now
  // on, each with its time.
  function watch(view, pick) {
    var states = [];
    function record() {
      var now = pick(shown(view));
      var last = states[states.length - 1];
      if (last && JSON.stringify(last.shown) === JSON.stringify(now)) { return; }
      states.push({ shown: now, at: performance.now() });
    }
    endEntrance(view);
    record();
    new MutationObserver(record).observe(byId('pane-' + view), {
      subtree: true, childList: true, characterData: true, attributes: true
    });
    return states;
  }

  function messageUp(view) {
    return until('the message', function () { return shown(view).message; })
      .then(function () { return performance.now(); });
  }

  // Figures (or none), then busy until the message. Resolves to its time.
  function busyUntilMessage(view, hasFigures) {
    if (!hasFigures) {
      mode.read = 'busy';
      return messageUp(view);
    }
    return until('the first figures', function () { return current(view); }).then(function () {
      mode.read = 'busy';
      return messageUp(view);
    });
  }

  // ---- Refresh -------------------------------------------------------------

  function button() { return byId('refresh'); }

  function isBlocked() {
    return button().disabled || button().getAttribute('aria-disabled') === 'true';
  }

  // How strongly `btn` draws its text and border against what they stand on,
  // once any fade between two looks has ended.
  function lookOf(btn) {
    btn.getAnimations().forEach(function (a) { a.finish(); });
    return {
      text: d.drawnContrast(btn),
      border: d.drawnContrast(btn, 'borderTopColor'),
      background: d.drawnContrast(btn, 'backgroundColor', btn.parentElement),
      cursor: getComputedStyle(btn).cursor
    };
  }

  // The look of an open button in the same place, the whole of it at `opacity`.
  function openLookAt(opacity) {
    var twin = button().cloneNode(true);
    twin.removeAttribute('id');
    twin.removeAttribute('aria-disabled');
    twin.style.opacity = opacity;
    button().parentElement.appendChild(twin);
    var look = lookOf(twin);
    twin.remove();
    return look;
  }

  function whenOpen() { return until('Refresh to open', function () { return !isBlocked(); }); }

  // A click once the button is open, whose read stays out until told; one that
  // `hangs` ends with the page's abort alone.
  function heldClick(how) {
    return whenOpen().then(function () {
      mode.read = how === 'hangs' ? how : 'held';
      button().click();
      mode.read = 'busy';
      return until('the click to be read', function () { return lastRead().is_ready; });
    }).then(lastRead);
  }

  // ---- the system clock goes back ------------------------------------------

  function setClockBack() {
    var RealDate = Date;
    window.Date = class extends RealDate {
      constructor() {
        if (arguments.length) { super(...arguments); } else { super(RealDate.now() - HOUR_MS); }
      }
      static now() { return RealDate.now() - HOUR_MS; }
    };
  }

  d.scenario('reads-clock-click', function () {
    var out = {};
    var sent = 0;
    return busyUntilMessage('traffic', true).then(function (at) {
      out.message_at = at;
      setClockBack();
      return d.sleep(2000);
    }).then(whenOpen).then(function () {
      sent = reads.length;
      button().click();
      return within(30000, function () { return reads.length >= sent + 2; });
    }).then(function () {
      out.reads = logged(sent);
      return out;
    });
  });

  d.scenario('reads-clock-retries', function () {
    var out = {};
    return until('the first figures', function () { return current('traffic'); }).then(function () {
      mode.read = 'busy';
      var sent = reads.length;
      return until('five busy answers', function () { return reads.length >= sent + 5; })
        .then(function () { out.from = reads[sent].at; });
    }).then(function () {
      setClockBack();
      return within(40000, function () { return shown('traffic').message; });
    }).then(function () {
      out.at = performance.now();
      return out;
    });
  });

  d.scenario('reads-clock-cadence', function () {
    return until('the first figures', function () { return current('traffic'); }).then(function () {
      var from = lastRead().at;
      var sent = reads.length;
      setClockBack();
      return within(30000, function () { return reads.length > sent; }).then(function () {
        return { from: from, at: reads.length > sent ? lastRead().at : null };
      });
    });
  });

  d.scenario('reads-clock-problems', function () {
    mode.problems = 'fails';
    return until('a failed problem list', function () { return problemReads.length === 1; })
      .then(function () { return d.sleep(100); }).then(function () {
        setClockBack();
        return within(40000, function () { return problemReads.length > 1; });
      }).then(function () { return { from: problemReads[0], at: problemReads[1] || null }; });
  });

  // ---- a new choice --------------------------------------------------------

  // An answer for the choice left behind, delivered after the newer one's.
  function lateScenario(name, view, as, first, second) {
    d.scenario(name, function () {
      var out = {};
      var old = null;
      var sent = 0;
      return until('the first figures', function () { return current(view); }).then(function () {
        first();
        return until('the first choice', function () { return current(view); });
      }).then(function () {
        mode.read = 'held';
        sent = reads.length;
        return until('its next read', function () { return reads.length > sent && lastRead().is_ready; });
      }).then(function () {
        old = lastRead();
        mode.read = 'good';
        second();
        return until('the second choice', function () { return current(view); });
      }).then(function () {
        out.old = logged(sent)[0];
        out.new = logged(sent)[1];
        out.answers_differ = old.requests !== lastRead().requests;
        out.before = shown(view);
        sent = reads.length;
        old.answer(as);
        return d.sleep(1000);
      }).then(function () {
        out.after = shown(view);
        out.sent_by_it = reads.length - sent;
        return until('the next read', function () { return reads.length > sent; });
      }).then(function () {
        out.next = logged(sent)[0];
        out.most_out = mostOut;
        return out;
      });
    });
  }

  function provider(i) {
    return function () {
      document.querySelectorAll('#body-now .provcard:not(.provcard--all) .provcard-scope')[i].click();
    };
  }
  function groupBy(dim) { return function () { byId('usage-groupby-k' + dim).click(); }; }

  ['good', 'busy'].forEach(function (as) {
    lateScenario('reads-late-' + as + '-provider', 'now', as, provider(0), provider(1));
    lateScenario('reads-late-' + as + '-group', 'traffic', as, groupBy('alias'), groupBy('provider'));
  });

  d.scenario('reads-range-over-message', function () {
    var out = {};
    var sent = 0;
    return busyUntilMessage('traffic', true).then(function () {
      sent = reads.length;
      d.pickWindow('week');
      out.states = watch('traffic', function (s) { return { message: s.message, loading: s.loading }; });
      return messageUp('traffic');
    }).then(function (at) {
      out.message_at = at;
      out.reads = logged(sent);
      out.most_out = mostOut;
      return out;
    });
  });

  // A click's read is out, the range changes, and the read fails only then.
  ['good', 'busy'].forEach(function (next) {
    d.scenario('reads-click-then-range-' + next, function () {
      var out = {};
      var sent = 0;
      var click = null;
      return busyUntilMessage('traffic', true).then(heldClick).then(function (read) {
        click = read;
        mode.read = next;
        sent = reads.length;
        d.pickWindow('week');
        return until('the new choice to be answered', function () {
          return next === 'good' ? current('traffic') : reads.length >= sent + 5;
        });
      }).then(function () {
        out.before = shown('traffic');
        click.answer('fails');
        return d.sleep(50);
      }).then(function () {
        out.after = shown('traffic');
        out.reads_at_failure = reads.length - sent;
        var count = reads.length;
        return until('two reads more', function () { return reads.length >= count + 2; });
      }).then(function () {
        out.click_dropped = click.aborted;
        out.reads = logged(sent);
        out.most_out = mostOut;
        return out;
      });
    });
  });

  // ---- the status reads fail while the database is busy --------------------

  // `cut` fails the usage reads too, until the page's own next one has.
  function outage(name, view, how, isCut) {
    d.scenario(name, function () {
      var out = {};
      return busyUntilMessage(view, true).then(function () {
        out.states = watch(view, function (s) { return { message: s.message, card: s.card, top: s.top }; });
        mode.status = how;
        if (isCut) { mode.read = 'fails'; }
        var sent = reads.length;
        return until('three failed rounds', function () {
          return failedRounds >= 3 && saysFailed() && reads.length > sent;
        });
      }).then(function () {
        out.failed_rounds = failedRounds;
        out.during = shown(view);
        mode.status = 'good';
        mode.read = 'busy';
        out.reads_before = reads.length;
        return messageUp(view);
      }).then(function (at) {
        out.message_at = at;
        out.good_round_at = goodRoundAt;
        out.first_busy_at = reads.length > out.reads_before ? reads[out.reads_before].at : null;
        return d.sleep(1000);
      }).then(function () {
        out.after = shown(view);
        return out;
      });
    });
  }

  // The section's words, height and place in its view, through three failed
  // rounds, a usage read among them, and the good round after. The view's own
  // status line comes and goes above all of it, so the place is not the page's.
  function outageWithoutFigures(name, view, how) {
    d.scenario(name, function () {
      var out = {};
      var sent = 0;
      return busyUntilMessage(view, false).then(function () {
        out.states = watch(view, function (s) {
          var box = section(view).getBoundingClientRect();
          var stack = section(view).parentElement.getBoundingClientRect();
          return { message: s.message, card: s.card, loading: s.loading,
            text: section(view).textContent, top: box.top - stack.top, height: box.height };
        });
        mode.status = how;
        sent = reads.length;
        return until('three failed rounds', function () {
          return failedRounds >= 3 && saysFailed() && reads.length > sent;
        });
      }).then(function () {
        out.failed_rounds = failedRounds;
        mode.status = 'good';
        var from = performance.now();
        return until('a good round', function () { return goodRoundAt > from && !saysFailed(); });
      }).then(function () { return d.sleep(1000); }).then(function () {
        out.figures = shown(view).figures;
        return out;
      });
    });
  }

  function saysFailed() {
    return (byId('verdict-note').textContent || '').indexOf(' - ') >= 0;
  }

  Object.keys(SECTIONS).forEach(function (view) {
    ['fails', 'hangs'].forEach(function (how) {
      outage('reads-status-' + how + '-' + view, view, how, false);
      outageWithoutFigures('reads-status-' + how + '-' + view + '-empty', view, how);
    });
    outage('reads-cut-' + view, view, 'fails', true);
  });

  // One failed round between two usage reads: after the page's first try of its
  // own the next is 20 s away, and a good round comes before it.
  Object.keys(SECTIONS).forEach(function (view) {
    d.scenario('reads-status-once-' + view, function () {
      var out = {};
      var sent = 0;
      return busyUntilMessage(view, true).then(function () {
        sent = reads.length;
        return until('a try of its own', function () { return reads.length > sent; });
      }).then(function () {
        sent = reads.length;
        mode.status = 'fails';
        return until('the message to go', function () { return !shown(view).message; });
      }).then(function () {
        mode.status = 'good';
        var from = performance.now();
        return until('a good round', function () { return goodRoundAt > from; });
      }).then(function () { return d.sleep(200); }).then(function () {
        out.message = shown(view).message;
        out.failed_rounds = failedRounds;
        out.sent = reads.length - sent;
        return out;
      });
    });
  });

  // The status reads start to fail during the 1 s retries, which go on, and
  // the busy limit passes meanwhile.
  d.scenario('reads-limit-in-outage', function () {
    var out = {};
    return until('the first figures', function () { return current('traffic'); }).then(function () {
      out.states = watch('traffic', function (s) { return { message: s.message }; });
      mode.read = 'busy';
      out.sent = reads.length;
      return until('five busy answers', function () { return reads.length >= out.sent + 5; });
    }).then(function () {
      mode.status = 'fails';
      return d.sleep(25000);
    }).then(function () {
      out.during = shown('traffic');
      out.sent = reads.length - out.sent;
      mode.status = 'good';
      return messageUp('traffic');
    }).then(function () { return out; });
  });

  // ---- the button while a click's read is out ------------------------------

  var ENDINGS = {
    good: function (read) { mode.read = 'good'; read.answer('good'); },
    busy: function (read) { read.answer('busy'); },
    fails: function (read) { read.answer('fails'); },
    range: function () { d.pickWindow('week'); },
    provider: provider(0),
    tab: function () { byId('tab-doctor').click(); },
    forbidden: function (read) { read.answer('forbidden'); },
    // The page's own time limit ends it: nothing is done here.
    timeout: function () {}
  };

  Object.keys(ENDINGS).forEach(function (how) {
    d.scenario('reads-button-' + how, function () {
      var out = {};
      var opened = [];
      var click = null;
      return busyUntilMessage('now', true).then(function () {
        return heldClick(how === 'timeout' ? 'hangs' : 'held');
      }).then(function (read) {
        click = read;
        out.look = lookOf(button());
        out.dimmed = openLookAt(0.45);
        new MutationObserver(function () { if (!isBlocked()) { opened.push(performance.now()); } })
          .observe(button(), { attributes: true });
        // A status round of the page's own lands in this time.
        return d.sleep(7000);
      }).then(function () {
        out.opened_while_out = opened.length;
        out.blocked_while_out = isBlocked();
        ENDINGS[how](click);
        return how === 'timeout'
          ? until('the page to give up', function () { return click.ended_at !== null; }) : null;
      }).then(function () {
        out.ended_at = performance.now();
        out.read_for_ms = (click.ended_at || out.ended_at) - click.at;
        return how === 'forbidden' ? d.sleep(3000) : whenOpen();
      }).then(function () {
        out.open_at = performance.now();
        out.blocked_after = isBlocked();
        out.look_after = lookOf(button());
        out.open = openLookAt(1);
        return out;
      });
    });
  });

  // Now's usage read was refused for good, so going back there from a click on
  // Traffic sends no read that could take the place of the click's.
  d.scenario('reads-button-refused', function () {
    var out = {};
    mode.read = 'refused';
    return until('the refusal', function () {
      var node = section('now');
      return node && node.querySelector('.incompatible-msg');
    }).then(function () {
      mode.read = 'good';
      byId('tab-traffic').click();
      return busyUntilMessage('traffic', true);
    }).then(heldClick).then(function (read) {
      var sent = reads.length;
      byId('tab-now').click();
      out.dropped = read.aborted;
      out.ended_at = performance.now();
      return whenOpen().then(function () {
        out.open_at = performance.now();
        out.sent = reads.length - sent;
        return out;
      });
    });
  });

  // The page's own try is out, and a click comes: it starts the status round
  // alone, and the button opens again with that round.
  d.scenario('reads-own-try-out', function () {
    var out = {};
    var own = null;
    return busyUntilMessage('traffic', true).then(function () {
      var sent = reads.length;
      mode.read = 'held';
      return until('its own try', function () { return reads.length > sent && lastRead().is_ready; });
    }).then(function () {
      own = lastRead();
      return whenOpen();
    }).then(function () {
      var sent = reads.length;
      button().click();
      out.blocked_by_round = isBlocked();
      return whenOpen().then(function () {
        out.open_while_out = own.ended_at === null;
        return d.sleep(1000);
      }).then(function () {
        out.sent = reads.length - sent;
        out.own_dropped = own.aborted;
        out.most_out = mostOut;
        mode.read = 'good';
        own.answer('good');
        return until('its figures', function () { return current('traffic'); });
      });
    }).then(function () { return out; });
  });

  // ---- the keyboard focus --------------------------------------------------

  // What Enter does on the focused control: a button that is disabled gets no
  // click from it, like the page's user; a synthetic key event never clicks.
  function pressEnter() { document.activeElement.click(); }

  function focusName() {
    var node = document.activeElement;
    return node ? node.id || node.tagName.toLowerCase() : null;
  }

  // Two frames and a pause: Chrome takes the focus off a disabled control when
  // it next renders, not at once.
  function rendered() {
    return new Promise(function (resolve) {
      requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(resolve, 100); }); });
    });
  }

  ['stays', 'moved'].forEach(function (how) {
    d.scenario('reads-focus-' + how, function () {
      var out = {};
      var click = null;
      var sent = 0;
      return busyUntilMessage('traffic', true).then(whenOpen).then(function () {
        button().focus();
        mode.read = 'held';
        sent = reads.length;
        pressEnter();
        // No frame is asked for here: under virtual time one can take longer
        // than the page lets a read run.
        return d.sleep(1000);
      }).then(function () {
        click = lastRead();
        out.during = focusName();
        pressEnter();
        out.sent = reads.length - sent;
        if (how === 'moved') { byId('tab-doctor').focus(); }
        return d.sleep(6000);
      }).then(function () {
        out.before_answer = focusName();
        out.still_out = click.ended_at === null;
        mode.read = 'good';
        click.answer('good');
        return until('the figures', function () { return current('traffic'); });
      }).then(whenOpen).then(rendered).then(function () {
        out.after = focusName();
        return out;
      });
    });
  });

  // No pointer exists here, so the page's own hover rule is given a class as
  // well, at its own place in the sheet and with its own weight.
  function hoverByClass() {
    Array.prototype.forEach.call(document.styleSheets, function (sheet) {
      for (var i = sheet.cssRules.length - 1; i >= 0; i--) {
        var rule = sheet.cssRules[i];
        if (rule.selectorText !== '.refresh:hover') { continue; }
        sheet.insertRule(rule.cssText.replace(':hover', '.is-hovered'), i + 1);
      }
    });
  }

  function hoveredLook() {
    button().classList.add('is-hovered');
    var look = lookOf(button());
    button().classList.remove('is-hovered');
    return look;
  }

  d.scenario('reads-focus-ring', function () {
    var out = {};
    hoverByClass();
    return busyUntilMessage('traffic', true).then(whenOpen).then(function () {
      button().focus();
      out.open = { look: lookOf(button()), hovered: hoveredLook() };
      mode.read = 'held';
      pressEnter();
      return d.sleep(1000);
    }).then(function () {
      var cs = getComputedStyle(button());
      out.still_out = lastRead().ended_at === null && isBlocked();
      out.ring = {
        is_drawn: button().matches(':focus-visible') && cs.outlineStyle === 'solid',
        inside: d.drawnContrast(button(), 'outlineColor'),
        outside: d.drawnContrast(button(), 'outlineColor', button().parentElement)
      };
      out.look = lookOf(button());
      out.hovered = hoveredLook();
      out.dimmed = openLookAt(0.45);
      out.dark = matchMedia('(prefers-color-scheme: dark)').matches;
      return out;
    });
  });

  // The same on a plain click, whose status round alone blocks the button.
  d.scenario('reads-focus-plain', function () {
    var out = {};
    return until('the first figures', function () { return current('traffic'); }).then(whenOpen)
      .then(function () {
        mode.status = 'hangs';
        button().focus();
        pressEnter();
        return rendered();
      }).then(function () {
        out.blocked = isBlocked();
        out.during = focusName();
        mode.status = 'good';
        return whenOpen();
      }).then(rendered).then(function () {
        out.after = focusName();
        return out;
      });
  });
})(window.routectlDriver);
