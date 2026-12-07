// ---- scenarios: a refresh marks the figures whose value moved -------------
//
// Test-only snippet injected after page_browser_driver.js. Every figure,
// numeric cell and meter carries its raw value in `data-v`; an observation
// snapshots each such node in the active view's body and, after a round,
// sorts the nodes the morph kept into those whose value moved and those whose
// value did not, reading the change mark on each.
(function (d) {
  'use strict';

  var CHANGED = 'changed';

  // Each /status answer moves every account window's used fraction (and so
  // its room and meter) by the answer's round, and nothing else on Accounts:
  // the driver counts and ages hold, so a round has both moved and held
  // figures. A scenario run with `routectlMotionHeld` set gets the answers
  // as served, so a refresh moves nothing.
  var answers = {};
  d.rewrite(function (url, text, n) {
    answers[url.pathname] = n + 1;
    if (url.pathname !== '/status' || window.routectlMotionHeld) { return text; }
    var agg = JSON.parse(text);
    agg.panels.accounts.data.accounts.forEach(function (row) {
      row.windows.forEach(function (w) {
        w.used = Math.min(1, w.used + n / 100);
        if (w.remaining !== null) { w.remaining = 1 - w.used; }
      });
    });
    return JSON.stringify(agg);
  });
  var FADE = 'changefade';

  // The view the address opens. The driver starts before the page's load
  // handler has selected it, so the tab bar cannot say yet.
  function addressView() {
    return location.hash.slice(1).split('?')[0];
  }

  function body(view) {
    return document.getElementById('body-' + view);
  }

  function settled(view) {
    return function () {
      var b = body(view);
      return !!b && !!b.querySelector('[data-v]') && !b.querySelector('.skeleton');
    };
  }

  function snapshot(view) {
    return Array.prototype.map.call(body(view).querySelectorAll('[data-v]'), function (node) {
      return { node: node, v: node.getAttribute('data-v') };
    });
  }

  function marked(view) {
    return body(view).querySelectorAll('.' + CHANGED).length;
  }

  function describe(node) {
    return node.tagName.toLowerCase() + '.' + node.className + '[' + node.getAttribute('data-v') + ']';
  }

  // The kept nodes of `before`, split by whether their value moved, with the
  // mark and computed animation of each.
  function compare(before) {
    var out = { moved: [], unmoved: [], replaced: 0 };
    before.forEach(function (s) {
      if (!s.node.isConnected) { out.replaced += 1; return; }
      var now = s.node.getAttribute('data-v');
      var seen = {
        node: describe(s.node),
        was: s.v,
        now: now,
        text: s.node.textContent,
        pct: s.node.style.getPropertyValue('--pct') || null,
        marked: s.node.classList.contains(CHANGED),
        animation: getComputedStyle(s.node).animationName
      };
      (now === s.v ? out.unmoved : out.moved).push(seen);
    });
    return out;
  }

  function firstMoved(before) {
    for (var i = 0; i < before.length; i++) {
      var s = before[i];
      if (s.node.isConnected && s.node.getAttribute('data-v') !== s.v) { return s.node; }
    }
    return null;
  }

  function fadeOf(node) {
    var running = node.getAnimations().filter(function (a) { return a.animationName === FADE; });
    return running.length ? running[0] : null;
  }

  // The end of `node`'s fade as the browser reports it. Headless Chrome under
  // a virtual-time budget renders too few frames for a CSS animation to reach
  // its end, so the event the page listens for is dispatched here.
  function endFade(node) {
    node.dispatchEvent(new AnimationEvent('animationend', { animationName: FADE, bubbles: true }));
  }

  // One refresh of the view on screen: the figures that moved are marked and
  // the rest are not. Then a probe figure that moved is followed: moving again
  // while its fade still runs restarts the fade (a new animation, not the
  // running one), and the fade's end clears the mark.
  d.scenario('motion-refresh', function () {
    var view = addressView();
    var out = {};
    var probe = null;
    var fade = null;
    return d.waitUntil('the view to settle', settled(view)).then(function () {
      out.first_paint_marked = marked(view);
      var before = snapshot(view);
      return d.waitFor('/status', 1).then(function () {
        out.round = compare(before);
        probe = firstMoved(before);
        if (!probe) { throw new Error('no figure moved across the round'); }
        out.probe = describe(probe);
        fade = fadeOf(probe);
        var again = snapshot(view);
        return d.waitFor('/status', 1).then(function () {
          var next = fadeOf(probe);
          out.second_round = {
            moved: compare(again.filter(function (s) { return s.node === probe; })).moved.length === 1,
            marked: probe.classList.contains(CHANGED),
            fading: !!fade && !!next,
            restarted: !!fade && !!next && next !== fade
          };
          endFade(probe);
          out.after_end = { marked: probe.classList.contains(CHANGED) };
          return out;
        });
      });
    });
  });

  // Leave the view, let its sources move on, and come back: the return is a
  // first paint of values the operator was not watching, so nothing is marked
  // even though values on kept nodes differ from what the pane last showed.
  d.scenario('motion-view-switch', function () {
    var home = addressView();
    var away = window.routectlMotionAway;
    var out = {};
    return d.waitUntil('the view to settle', settled(home)).then(function () {
      var before = snapshot(home);
      document.getElementById('tab-' + away).click();
      return d.waitFor('/status', 2).then(function () {
        document.getElementById('tab-' + home).click();
        out.on_return = compare(before);
        out.on_return_marked = marked(home);
        return out;
      });
    });
  });

  // ---- scenarios: a bar grows to its value once ----------------------------

  var BAR_FILLS = '.meter-fill, .sharebar-fill';

  function fills(view) {
    return Array.prototype.slice.call(body(view).querySelectorAll(BAR_FILLS));
  }

  // Each of `list`'s fills: whether it is still on the page, its computed
  // animation, its value, and how much of its track it covers on screen now
  // (a transform included).
  function bars(list) {
    return list.map(function (fill) {
      var track = fill.parentNode.getBoundingClientRect().width;
      return {
        node: describe(fill),
        connected: fill.isConnected,
        animation: getComputedStyle(fill).animationName,
        pct: Number(fill.style.getPropertyValue('--pct')),
        drawn_pct: track > 0 ? fill.getBoundingClientRect().width / track * 100 : null
      };
    });
  }

  // `view`'s first fills, read in the same poll that finds them, before any
  // later morph or the settle delay.
  function firstFills(view) {
    var seen = null;
    return d.waitUntil(view + ' bars', function () {
      if (!seen && body(view) && fills(view).length) { seen = { nodes: fills(view), bars: bars(fills(view)) }; }
      return seen;
    }).then(function () { return seen; });
  }

  function show(view) {
    document.getElementById('tab-' + view).click();
  }

  // Accounts is painted first; Now is first painted after a switch to it,
  // its bars once the sections above them have had their first answers. The
  // fills each first paint drew are then read after a refresh that moves
  // nothing, and on each return to their view after the other was shown.
  d.scenario('bar-grow-once', function () {
    var out = {};
    var acct = null;
    var now = null;
    return firstFills('accounts').then(function (first) {
      acct = first.nodes;
      out.accounts_first = first.bars;
      return d.waitFor('/status', 1);
    }).then(function () {
      out.accounts_refresh = bars(acct);
      show('now');
      return firstFills('now');
    }).then(function (first) {
      now = first.nodes;
      out.now_first = first.bars;
      return d.waitFor('/status', 1);
    }).then(function () {
      out.now_refresh = bars(now);
      show('accounts');
      out.accounts_return = bars(acct);
      show('now');
      out.now_return = bars(now);
      return out;
    });
  });

  // How many answers each source has had so far, so a read can show that no
  // refresh came between two others.
  function answerCounts() {
    return { status: answers['/status'] || 0, query: answers['/status/query'] || 0 };
  }

  function growing(list) {
    return list.filter(function (fill) { return fill.classList.contains('bar-grow'); }).length;
  }

  // Accounts' first fills, and in the same task that finds them (inside
  // their grow) a switch to Now and straight back, before any refresh.
  d.scenario('bar-grow-quick-switch', function () {
    var out = null;
    return d.waitUntil('accounts bars', function () {
      if (!out && body('accounts') && fills('accounts').length) {
        var acct = fills('accounts');
        out = { answers_before: answerCounts(), first: bars(acct), growing_at_switch: growing(acct) };
        show('now');
        show('accounts');
        out.on_return = bars(acct);
        out.answers_after = answerCounts();
      }
      return out;
    });
  });

  // Long enough that no query answer reaches the page before the read.
  var QUERY_HOLD_MS = 5000;

  // Accounts' first fills, read again once the grow has run its length with
  // no answer from any source in between (query answers are held back), so
  // no morph settled them.
  d.scenario('bar-grow-settles-alone', function () {
    var acct = null;
    var out = {};
    var growMs = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--dur-enter'));
    d.hold(function (url) { return url.pathname === '/status/query' ? QUERY_HOLD_MS : 0; });
    return d.waitUntil('accounts bars', function () {
      if (!acct && body('accounts') && fills('accounts').length) {
        acct = fills('accounts');
        out.answers_before = answerCounts();
        out.growing_at_first = growing(acct);
      }
      return acct;
    }).then(function () {
      return d.sleep(growMs);
    }).then(function () {
      out.after = bars(acct);
      out.answers_after = answerCounts();
      return out;
    });
  });

  // With every grow held at its start, each fill of the first paint as drawn.
  d.scenario('bar-grow-start', function () {
    var hold = document.createElement('style');
    hold.textContent = '.bar-grow { animation-play-state: paused !important; }';
    document.head.appendChild(hold);
    return firstFills(addressView()).then(function (first) { return { first: first.bars }; });
  });

  // Under reduced motion the first paint already draws each bar at its value.
  d.scenario('bar-grow-reduced', function () {
    return firstFills(addressView()).then(function (first) { return { first: first.bars }; });
  });

  // ---- scenarios: an attention item slides in once -------------------------

  var ATTN_ENTER = 'attnenter';

  function attnItems(view) {
    return Array.prototype.slice.call(body(view).querySelectorAll('.attn-item'));
  }

  // How many of `view`'s attention items run their entrance now.
  function entering(view) {
    return attnItems(view).filter(function (row) {
      return row.getAnimations().some(function (a) {
        return a.animationName === ATTN_ENTER && a.playState === 'running';
      });
    }).length;
  }

  // Waits for `view`'s items and reads, in the poll that finds them, how
  // many run their entrance.
  function itemsDrawn(view, out, key) {
    return function () {
      if (!body(view) || !attnItems(view).length) { return false; }
      if (!(key in out)) { out[key] = entering(view); }
      return true;
    };
  }

  // Now's first paint, a switch to Traffic and back, a switch to Doctor and
  // back, each read at 0 ms after the switch, in the same task. Then, from
  // the next /status answer on, the attention panel carries one more item
  // under a key no answer had before, read in the poll that finds it.
  d.scenario('attn-enter', function () {
    var added = { on: false };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status' || !added.on) { return text; }
      var agg = JSON.parse(text);
      var items = agg.panels.attention.data.items;
      var extra = JSON.parse(JSON.stringify(items[0]));
      extra.key = extra.key + '-entering';
      items.push(extra);
      return JSON.stringify(agg);
    });
    var out = {};
    return d.waitUntil('Now attention items', itemsDrawn('now', out, 'now_first')).then(function () {
      out.now_items = attnItems('now').length;
      return d.waitUntil('a Now settle', function () { return entering('now') === 0; });
    }).then(function () {
      show('traffic');
      show('now');
      out.after_traffic = entering('now');
      show('doctor');
      return d.waitUntil('Doctor attention items', itemsDrawn('doctor', out, 'doctor_first'));
    }).then(function () {
      return d.waitUntil('a Doctor settle', function () { return entering('doctor') === 0; });
    }).then(function () {
      show('now');
      out.after_doctor = entering('now');
      show('doctor');
      out.doctor_return = entering('doctor');
      show('now');
      added.on = true;
      var before = attnItems('now').map(function (row) { return row.id; });
      return d.waitUntil('the new item', function () {
        var fresh = attnItems('now').filter(function (row) { return before.indexOf(row.id) < 0; });
        if (!fresh.length) { return null; }
        return {
          new_items: fresh.length,
          new_entering: fresh.filter(function (row) {
            return row.getAnimations().some(function (a) { return a.animationName === ATTN_ENTER; });
          }).length,
          entering: entering('now')
        };
      });
    }).then(function (refresh) {
      out.refresh = refresh;
      return out;
    });
  });
})(window.routectlDriver);
