// Test-only driver for the headless-Chrome page tests. page_browser_tests.rs
// injects it, any topic snippets and one `routectlDriver.run(<name>)` call
// just before </body>, after the page script; the served page never carries
// it. A scenario runs on the page's own clock, which headless Chrome advances
// as virtual time, and its result is written as JSON into one <pre> element
// that the test reads back from --dump-dom.
//
// Virtual time does not advance while a real fetch is pending, so a scenario
// that needs an answer held or reordered registers a hold rule: the real
// answer is read at once and handed to the page only after the rule's delay
// on the page's timers. A scenario that needs an answer shaped differently
// from the fixtures registers a rewrite rule over the answer's text.
(function () {
  'use strict';

  var RESULT_ID = 'browser-driver-result';
  var WAIT_LIMIT_MS = 20000;
  var POLL_MS = 25;
  // Long enough for the page to parse an answer and finish its render pass.
  var SETTLE_MS = 100;

  var scenarios = {};
  var requests = [];
  var delivered = {};
  var holdRules = [];
  var rewriteRules = [];
  var realFetch = window.fetch.bind(window);

  function abortError() {
    return new DOMException('The operation was aborted.', 'AbortError');
  }

  // Resolve after `ms` of page time, or reject the way the page's own fetch
  // would if `signal` aborts first.
  function heldFor(ms, signal) {
    if (ms <= 0) { return Promise.resolve(); }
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

  // An answer's body as the page receives it: each rewrite rule maps the
  // text, given the URL and how many answers for that path came before.
  function rewritten(url, text) {
    var n = delivered[url.pathname] || 0;
    return rewriteRules.reduce(function (body, rule) { return rule(url, body, n); }, text);
  }

  function holdFor(url, init) {
    var ms = 0;
    holdRules.forEach(function (rule) { ms = Math.max(ms, Number(rule(url, init)) || 0); });
    return ms;
  }

  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    var signal = init && init.signal;
    requests.push({
      url: url.href,
      method: (init && init.method) || 'GET',
      body: (init && typeof init.body === 'string') ? init.body : null
    });
    var holdMs = holdFor(url, init);
    return realFetch(input, init).then(function (resp) {
      return resp.text().then(function (text) {
        return heldFor(holdMs, signal).then(function () {
          var body = rewritten(url, text);
          delivered[url.pathname] = (delivered[url.pathname] || 0) + 1;
          return new Response(body, {
            status: resp.status,
            statusText: resp.statusText,
            headers: resp.headers
          });
        });
      });
    });
  };

  function sleep(ms) {
    return new Promise(function (resolve) { setTimeout(resolve, ms); });
  }

  function waitUntil(label, test, limitMs) {
    var limit = limitMs || WAIT_LIMIT_MS;
    var waited = 0;
    return new Promise(function (resolve, reject) {
      (function poll() {
        var value = test();
        if (value) { setTimeout(function () { resolve(value); }, SETTLE_MS); return; }
        if (waited >= limit) { reject(new Error('waited ' + limit + ' ms for ' + label)); return; }
        waited += POLL_MS;
        setTimeout(poll, POLL_MS);
      })();
    });
  }

  // Wait until `n` more answers for `path` have been handed to the page,
  // counted from the call.
  function waitFor(path, n) {
    var target = (delivered[path] || 0) + n;
    return waitUntil(n + ' more ' + path + ' answers', function () {
      return (delivered[path] || 0) >= target;
    });
  }

  function waitForElement(id) {
    return waitUntil('#' + id, function () { return document.getElementById(id); });
  }

  // `observe()` now, then once after each of `rounds` further answers for
  // `path`: { baseline, rounds: [...] }.
  function acrossRounds(path, rounds, observe) {
    var out = { baseline: observe(), rounds: [] };
    var step = Promise.resolve();
    for (var i = 0; i < rounds; i++) {
      step = step.then(function () { return waitFor(path, 1); })
        .then(function () { out.rounds.push(observe()); });
    }
    return step.then(function () { return out; });
  }

  // Focus `node`, clear any selection, and press Ctrl+A on it as a keydown
  // that bubbles from the focused element the way a key press does. Reports
  // the focus, whether the page took over the key, and the selection after.
  function pressSelectAll(node) {
    node.focus();
    window.getSelection().removeAllRanges();
    var ev = new KeyboardEvent('keydown', {
      key: 'a', code: 'KeyA', ctrlKey: true, bubbles: true, cancelable: true
    });
    document.activeElement.dispatchEvent(ev);
    var out = {
      focused: document.activeElement === node,
      prevented: ev.defaultPrevented,
      selection: window.getSelection().toString()
    };
    window.getSelection().removeAllRanges();
    return out;
  }

  function report(out) {
    out.requests = requests;
    var pre = document.createElement('pre');
    pre.id = RESULT_ID;
    pre.textContent = JSON.stringify(out);
    document.body.appendChild(pre);
  }

  function run(name) {
    var fn = scenarios[name];
    var started = fn
      ? Promise.resolve().then(function () { return fn(api); })
      : Promise.reject(new Error('no scenario named ' + name));
    started.then(function (result) {
      report({ scenario: name, done: true, error: null, result: result });
    }, function (err) {
      report({ scenario: name, done: false, error: String((err && err.stack) || err), result: null });
    });
  }

  // The text a sighted reader sees in `node`: its text with every visually
  // hidden part left out. Null for no node.
  function shownText(node) {
    if (!node) { return null; }
    var copy = node.cloneNode(true);
    Array.prototype.forEach.call(copy.querySelectorAll('.sr-only'), function (n) {
      n.parentNode.removeChild(n);
    });
    return copy.textContent;
  }

  // What a `partial` mark says without a pointer: its whole text, the
  // visually hidden part included, and whether that part is really hidden.
  function spokenMark(node) {
    if (!node) { return null; }
    var hidden = node.querySelector('.sr-only');
    var box = hidden ? hidden.getBoundingClientRect() : null;
    return {
      text: node.textContent,
      hidden_part_hidden: !!box && box.width <= 1 && box.height <= 1 &&
        getComputedStyle(hidden).overflow === 'hidden'
    };
  }

  // The accessible name Chrome computes from `node`'s content, the text a
  // screen reader is handed for it: read as the name of a probe labelled by
  // the node, so a plain container (which has no name of its own) gets one.
  // Needs Chrome's ComputedAccessibilityInfo feature, which the harness turns
  // on; without it this throws rather than report a name nobody computed.
  // Null for no node.
  function accessibleName(node) {
    if (!node) { return null; }
    var probe = document.createElement('span');
    if (!('computedName' in probe)) {
      throw new Error('Chrome exposes no computedName: ComputedAccessibilityInfo is off');
    }
    var hadId = node.hasAttribute('id');
    if (!hadId) { node.id = 'driver-named-' + Math.random().toString(36).slice(2); }
    probe.setAttribute('role', 'img');
    probe.setAttribute('aria-labelledby', node.id);
    document.body.appendChild(probe);
    var name = probe.computedName;
    probe.remove();
    if (!hadId) { node.removeAttribute('id'); }
    return name;
  }

  // Texts of an earlier cost form, a star on a figure and the note that
  // explained it, that `root` holds: in its text (hidden text included) and
  // in every title and aria label or description under it.
  var OLD_COST_MARK = /\$[\d.,]+[KMB]?\s*(?:\*|at API prices)|\*\s*at API prices/g;

  function oldCostMarksIn(root) {
    var texts = [root.textContent];
    Array.prototype.forEach.call(root.querySelectorAll('*'), function (n) {
      ['title', 'aria-label', 'aria-description'].forEach(function (name) {
        if (n.hasAttribute(name)) { texts.push(n.getAttribute(name)); }
      });
    });
    return texts.reduce(function (out, text) { return out.concat(text.match(OLD_COST_MARK) || []); }, []);
  }

  // The earlier marks found under `root`, and how many the same search finds
  // in a copy of `root` for each form planted in it alone: a starred figure,
  // a figure's hidden words, the note under the figures and a title.
  function oldCostMarks(root) {
    function planted(html, title) {
      var copy = root.cloneNode(true);
      var node = document.createElement('p');
      html.forEach(function (text) {
        var part = document.createElement('span');
        part.textContent = text;
        node.appendChild(part);
      });
      if (title) { node.title = title; }
      copy.appendChild(node);
      return oldCostMarksIn(copy).length;
    }
    return {
      found: oldCostMarksIn(root),
      planted: [
        planted(['$', '40.25', '*'], null),
        planted(['$', '40.25', ' at API prices'], null),
        planted(['* at API prices'], null),
        planted([], '* at API prices')
      ]
    };
  }

  function boxOf(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, top: r.top, bottom: r.bottom };
  }

  // What keyboard focus on `node` shows: the page's hint, its text and box,
  // and whether `host` (the box that must hold still) or the page's size
  // changed with it; then the hint after Escape, after focus comes back, and
  // after focus leaves.
  function hintOnFocus(node, host) {
    function shown() {
      var hint = document.getElementById('hint');
      return !!hint && hint.matches(':popover-open') && getComputedStyle(hint).visibility === 'visible';
    }
    function sizes() {
      var root = document.documentElement;
      var b = boxOf(host);
      return [b.right - b.left, b.bottom - b.top, root.scrollWidth, root.scrollHeight];
    }
    // A pane still sliding in measures its boxes a fraction off.
    node.closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
    var before = sizes();
    var out = { before_focus: shown() };
    node.focus();
    out.focused = document.activeElement === node;
    out.focus_visible = node.matches(':focus-visible');
    out.outline = getComputedStyle(node).outlineStyle;
    out.shown = shown();
    var hint = document.getElementById('hint');
    out.text = hint ? hint.textContent : null;
    out.box = hint ? boxOf(hint) : null;
    out.lines_kept = hint ? /^(pre|pre-line|pre-wrap)$/.test(getComputedStyle(hint).whiteSpace) : null;
    out.text_overflows = hint ? hint.scrollWidth > hint.clientWidth : null;
    out.node_box = boxOf(node);
    out.window = {
      top: document.getElementById('topbar').getBoundingClientRect().bottom,
      width: document.documentElement.clientWidth,
      height: window.innerHeight
    };
    out.sizes = { before: before, focused: sizes() };
    node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    out.after_escape = shown();
    node.blur();
    node.focus();
    out.shown_again = shown();
    node.blur();
    out.after_blur = shown();
    return out;
  }

  // Whether `node` has focus, and the hint the page draws for it now.
  function hintNow(node) {
    var hint = document.getElementById('hint');
    return {
      focused: document.activeElement === node,
      shown: hint.matches(':popover-open'),
      text: hint.textContent,
      box: boxOf(hint),
      node_box: boxOf(node)
    };
  }

  // The ids of the keyboard stops drawn under `root`, in Tab order (no node
  // of the page has a positive tabindex); a stop without an id reads as its
  // tag name.
  function tabStops(root) {
    return Array.prototype.filter.call(root.querySelectorAll('*'), function (n) {
      return n.tabIndex >= 0 && !n.disabled && n.getClientRects().length > 0;
    }).map(function (n) { return n.id || n.tagName.toLowerCase(); });
  }

  // The boxes of `nodes` as drawn, then with the content of `holder` replaced
  // by its shown text alone. Leaves `holder` that way.
  function boxesWithPlainText(holder, nodes) {
    var drawn = nodes.map(boxOf);
    holder.textContent = shownText(holder);
    return { drawn: drawn, plain: nodes.map(boxOf) };
  }

  // The text of the nodes `aria-describedby` names on `node`, null for none.
  function describedText(node) {
    var ids = (node.getAttribute('aria-describedby') || '').split(' ').filter(Boolean);
    return ids.length ? ids.map(function (id) {
      return document.getElementById(id).textContent;
    }).join(' ') : null;
  }

  // How the metric is named: `node`'s shown text, its accessible name, the
  // title a pointer finds on it, and what focus on its trigger shows.
  function metricLabel(node, host) {
    var titled = node.closest('[title]') || node.querySelector('[title]');
    var trigger = node.querySelector('button, [tabindex="0"]');
    return {
      shown: shownText(node),
      name: accessibleName(node),
      title: titled ? titled.title : null,
      trigger_title: trigger ? trigger.title || null : null,
      trigger_name: trigger ? trigger.computedName : null,
      trigger_description: trigger ? describedText(trigger) : null,
      hint: trigger ? hintOnFocus(trigger, host) : null
    };
  }

  // The type of a figure's leading `~` beside the type of its numeral (the
  // figure's own text). Null for no figure or no `~`.
  function approxType(fig) {
    var tilde = fig && fig.querySelector('.fig-approx');
    if (!tilde) { return null; }
    var styleOf = function (node) {
      var cs = getComputedStyle(node);
      return { size: cs.fontSize, color: cs.color };
    };
    return { text: tilde.textContent, tilde: styleOf(tilde), number: styleOf(fig) };
  }

  // Where each usage meter in every `cardSelector` card ends, in CSS px: its
  // bar's right edge and its used figure's left and right edges, plus the
  // drawn width of each figure, so a test can tell the figures differ.
  function barEdges(cardSelector) {
    var cards = Array.prototype.map.call(document.querySelectorAll(cardSelector), function (card) {
      var meters = Array.prototype.filter.call(card.querySelectorAll('.meter'), function (m) {
        return !!m.querySelector('.meter-bar');
      });
      return {
        id: card.id,
        meters: meters.map(function (m) {
          var bar = m.querySelector('.meter-bar').getBoundingClientRect();
          var pct = m.querySelector('.meter-pct');
          var pctBox = pct.getBoundingClientRect();
          var range = document.createRange();
          range.selectNodeContents(pct);
          return {
            pct: pct.textContent,
            bar_left: bar.left,
            bar_right: bar.right,
            pct_left: pctBox.left,
            pct_right: pctBox.right,
            pct_text_width: range.getBoundingClientRect().width
          };
        })
      };
    });
    return {
      inner_width: window.innerWidth,
      root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
      dark: matchMedia('(prefers-color-scheme: dark)').matches,
      page_scrolls_sideways:
        document.documentElement.scrollWidth > document.documentElement.clientWidth,
      cards: cards
    };
  }

  // One range button of the picker, open or not.
  function rangeButton(name) {
    var btn = document.querySelector('#windowsel button[data-window="' + name + '"]');
    if (!btn) { throw new Error('no range button ' + name); }
    return btn;
  }

  // Pick a range the way a user does: open the picker from its button,
  // then click the range. Throws when the picker does not open.
  function pickWindow(name) {
    var btn = rangeButton(name);
    var picker = document.getElementById('windowsel');
    if (!picker.matches(':popover-open')) { document.getElementById('range-trigger').click(); }
    if (!picker.matches(':popover-open')) { throw new Error('the range picker did not open'); }
    btn.click();
    return btn;
  }

  // ---- what is drawn -------------------------------------------------------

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

  // Every background under `node`'s content, each with the opacity it is
  // shown at.
  function paintBehind(node) {
    var chain = [];
    for (var n = node; n; n = n.parentElement) { chain.unshift(n); }
    paint('#fff', 1);
    chain.forEach(function (n) { paint(getComputedStyle(n).backgroundColor, shownOpacity(n)); });
  }

  // The WCAG contrast of one color `node` draws over its own background (its
  // text, or the computed color `prop`) against the background of `beside`:
  // the node itself, or one it stands on.
  function drawnContrast(node, prop, beside) {
    paintBehind(beside || node);
    var behind = luminance();
    paintBehind(node);
    paint(getComputedStyle(node)[prop || 'color'], shownOpacity(node));
    var ink = luminance();
    return Math.max(ink, behind) / Math.min(ink, behind);
  }

  var api = {
    scenario: function (name, fn) { scenarios[name] = fn; },
    hold: function (rule) { holdRules.push(rule); },
    rewrite: function (rule) { rewriteRules.push(rule); },
    run: run,
    sleep: sleep,
    waitUntil: waitUntil,
    waitFor: waitFor,
    waitForElement: waitForElement,
    acrossRounds: acrossRounds,
    pressSelectAll: pressSelectAll,
    shownText: shownText,
    spokenMark: spokenMark,
    accessibleName: accessibleName,
    oldCostMarks: oldCostMarks,
    metricLabel: metricLabel,
    hintNow: hintNow,
    tabStops: tabStops,
    boxesWithPlainText: boxesWithPlainText,
    barEdges: barEdges,
    approxType: approxType,
    rangeButton: rangeButton,
    pickWindow: pickWindow,
    shownOpacity: shownOpacity,
    drawnContrast: drawnContrast
  };
  window.routectlDriver = api;
})();

// ---- scenarios: a refresh keeps the nodes the operator is using ----------
//
// Each observation reads node identity from the reference taken at setup
// and state from the live document, and carries one `figure` text whose
// change across rounds proves the rounds repainted.
(function (d) {
  'use strict';

  function byId(id) {
    var node = document.getElementById(id);
    if (!node) { throw new Error('no element #' + id); }
    return node;
  }

  // The first capability-write counter, which moves every round.
  var DOCTOR_FIGURE = '#body-doctor [data-unit="Capability writes"] .doccount-value';

  function textOf(selector) {
    var node = document.querySelector(selector);
    if (!node) { throw new Error('no element matches ' + selector); }
    return node.textContent;
  }

  function focusObservation(node, figureSelector) {
    return {
      same_node: node === document.getElementById(node.id),
      connected: node.isConnected,
      focused: document.activeElement === node,
      figure: textOf(figureSelector)
    };
  }

  d.scenario('overview-provider-focus', function () {
    return d.waitForElement('overview-provider-all').then(function (btn) {
      btn.focus();
      return d.acrossRounds('/status/query', 2, function () {
        return focusObservation(btn, '#overview-provider-all .provcard-facts');
      });
    });
  });

  d.scenario('usage-groupby-focus', function () {
    return d.waitForElement('usage-groupby-kalias').then(function (btn) {
      btn.focus();
      btn.click();
      return d.waitFor('/status/query', 1).then(function () {
        return d.acrossRounds('/status/query', 2, function () {
          var obs = focusObservation(btn, '#traffic-groups tbody');
          obs.pressed = byId('usage-groupby-kalias').getAttribute('aria-pressed') === 'true';
          return obs;
        });
      });
    });
  });

  d.scenario('config-row-focus', function () {
    return d.waitForElement('config-models-kglm-toggle').then(function (toggle) {
      toggle.focus();
      toggle.click();
      var detail = byId('config-models-kglm-detail');
      var cells = byId('config-capabilities-cells');
      cells.open = true;
      return d.acrossRounds('/status', 2, function () {
        var obs = focusObservation(toggle, '#body-config .cfgstrip');
        obs.expanded = byId('config-models-kglm-toggle').getAttribute('aria-expanded') === 'true';
        obs.same_detail = detail === document.getElementById(detail.id);
        obs.detail_shown = !byId('config-models-kglm-detail').hidden;
        obs.same_disclosure = cells === document.getElementById(cells.id);
        obs.disclosure_open = byId('config-capabilities-cells').open;
        return obs;
      });
    });
  });

  d.scenario('doctor-selection', function () {
    return d.waitUntil('a doctor fix command', function () {
      return document.querySelector('#body-doctor .attn-fix-code');
    }).then(function (fix) {
      var node = fix.firstChild;
      var range = document.createRange();
      range.setStart(node, 0);
      range.setEnd(node, node.nodeValue.length);
      var sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
      var picked = sel.toString();
      return d.acrossRounds('/status', 2, function () {
        var now = window.getSelection();
        return {
          picked: picked,
          selection: now.toString(),
          same_text: picked !== '' && now.toString() === picked,
          same_anchor: now.anchorNode === node,
          connected: node.isConnected,
          figure: textOf(DOCTOR_FIGURE)
        };
      });
    });
  });
})(window.routectlDriver);

// ---- scenarios: what the Config view shows ------------------------------
//
// Each reads the rendered DOM as an operator sees it: innerText (so CSS
// text-transform applies) and box positions at the window the test sets.
(function (d) {
  'use strict';

  var SERVED_VERSION = '9.9.9-test';
  var PRICED_MODEL = 'config-models-kglm';
  var SLACK_PX = 1;

  function distinctLineTops(range) {
    var tops = [];
    Array.prototype.forEach.call(range.getClientRects(), function (r) {
      if (r.width <= 0 || r.height <= 0) { return; }
      if (!tops.some(function (t) { return Math.abs(t - r.top) <= SLACK_PX; })) {
        tops.push(r.top);
      }
    });
    return tops.length;
  }

  // How many lines the leading figure of a value (its text up to the first
  // space) is drawn on.
  function figureLines(dd) {
    var text = dd.firstChild;
    if (!text || text.nodeType !== Node.TEXT_NODE) { return 0; }
    var cut = text.nodeValue.indexOf(' ');
    var range = document.createRange();
    range.setStart(text, 0);
    range.setEnd(text, cut < 0 ? text.nodeValue.length : cut);
    return distinctLineTops(range);
  }

  // The text of each line `node` is drawn on, top to bottom.
  function drawnLines(node) {
    var lines = [];
    var walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    for (var text = walker.nextNode(); text; text = walker.nextNode()) {
      for (var i = 0; i < text.nodeValue.length; i++) {
        var range = document.createRange();
        range.setStart(text, i);
        range.setEnd(text, i + 1);
        var r = range.getClientRects()[0];
        if (!r) { continue; }
        var last = lines[lines.length - 1];
        if (!last || Math.abs(last.top - r.top) > SLACK_PX) {
          lines.push({ top: r.top, text: '' });
          last = lines[lines.length - 1];
        }
        last.text += text.nodeValue.charAt(i);
      }
    }
    return lines.map(function (l) { return l.text.trim(); });
  }

  function pricePair(def) {
    var dt = def.querySelector('dt');
    var dd = def.querySelector('dd');
    var lr = dt.getBoundingClientRect();
    var vr = dd.getBoundingClientRect();
    return {
      label: dt.innerText,
      label_lines: drawnLines(dt),
      value: dd.innerText,
      label_left: lr.left,
      value_left: vr.left,
      value_below_label: vr.top >= lr.bottom - SLACK_PX,
      figure_lines: figureLines(dd)
    };
  }

  // A second pool beside the served fill-first one: the same row under
  // another key and the other strategy, so one table holds both.
  var SPREAD_POOL = 'spread-pool';
  var SPREAD_SELECTION = 'sticky-least-loaded';

  d.scenario('config-pools', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var pools = agg.panels.config.data.pools;
      var spread = JSON.parse(JSON.stringify(pools[0]));
      spread.pool = SPREAD_POOL;
      spread.seat_selection = SPREAD_SELECTION;
      pools.push(spread);
      return JSON.stringify(agg);
    });
    return d.waitUntil('both pools', function () {
      var tbl = document.getElementById('config-pools');
      return tbl && tbl.querySelectorAll('tbody > tr').length === 2 && tbl;
    }).then(function (tbl) {
      return {
        spread_selection: SPREAD_SELECTION,
        head_color: getComputedStyle(tbl.querySelector('thead th')).color,
        heads: Array.prototype.map.call(tbl.querySelectorAll('thead th'), function (th) {
          return th.innerText;
        }),
        rows: Array.prototype.map.call(tbl.querySelectorAll('tbody > tr'), function (tr) {
          var cells = tr.children;
          var list = cells[2].querySelector('.cfgpool-members');
          var note = cells[2].querySelector('.cfgpool-order');
          return {
            pool: cells[0].innerText,
            seat_selection: cells[1].innerText,
            list_tag: list ? list.tagName.toLowerCase() : null,
            order_note: note ? note.innerText : null,
            order_note_color: note ? getComputedStyle(note).color : null,
            cell_text: cells[2].innerText,
            members: Array.prototype.map.call(
              cells[2].querySelectorAll('.cfgpool-member'), function (li) {
                var login = li.querySelector('.cfgpool-login');
                return {
                  name: li.querySelector('.cfgpool-entry').textContent,
                  login: login ? login.textContent : null,
                  login_faint: !!login && login.classList.contains('mag-zero'),
                  copied: li.innerText
                };
              })
          };
        })
      };
    });
  });

  d.scenario('config-prices', function () {
    return d.waitForElement(PRICED_MODEL + '-toggle').then(function (toggle) {
      toggle.click();
      return d.waitUntil('the priced detail to open', function () {
        var row = document.getElementById(PRICED_MODEL + '-detail');
        return row && !row.hidden && row;
      });
    }).then(function (row) {
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        pairs: Array.prototype.map.call(row.querySelectorAll('.deflist .def'), pricePair)
      };
    });
  });

  // Serves the config source with `plant` applied and reads the strip's
  // facts, label to value, in drawn order.
  function servedStrip(plant) {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      plant(agg.panels.config.data.source);
      return JSON.stringify(agg);
    });
    return d.waitUntil('the source strip', function () {
      return document.querySelector('#body-config .cfgstrip');
    }).then(function (strip) {
      return Array.prototype.map.call(strip.querySelectorAll('.cfgfact:not(.cfgfact--path)'), function (f) {
        return [f.querySelector('.cfgfact-label').textContent,
          f.querySelector('.cfgfact-value').textContent];
      });
    });
  }

  d.scenario('config-version', function () {
    return servedStrip(function (source) { source.version = SERVED_VERSION; })
      .then(function (pairs) {
        var facts = {};
        pairs.forEach(function (p) { facts[p[0]] = p[1]; });
        return { served: SERVED_VERSION, facts: facts };
      });
  });

  // Counts no fixture carries, and unequal, so a swapped or dropped field
  // cannot pass.
  var PLANTED_ALIASES = 3;
  var PLANTED_PROVIDERS = 4;

  d.scenario('config-source-counts', function () {
    return servedStrip(function (source) {
      source.alias_count = PLANTED_ALIASES;
      source.provider_count = PLANTED_PROVIDERS;
    }).then(function (pairs) {
      return { aliases: PLANTED_ALIASES, providers: PLANTED_PROVIDERS, facts: pairs };
    });
  });

  // The heads and labels a view draws, as read on screen, each with the
  // selector that found it.
  var LABEL_SELECTORS = {
    traffic: ['thead th', '.gblabel'],
    config: ['thead th', '.cfgfact-label', '.footnote'],
    doctor: ['.doccount-label', '.docfix-label', '.dockind-title']
  };

  function viewLabels(view) {
    var body = document.getElementById('body-' + view);
    var out = [];
    LABEL_SELECTORS[view].forEach(function (sel) {
      Array.prototype.forEach.call(body.querySelectorAll(sel), function (n) {
        var text = n.innerText.trim();
        if (text) { out.push({ view: view, selector: sel, text: text }); }
      });
    });
    return out;
  }

  function openLabelView(view, ready) {
    document.getElementById('tab-' + view).click();
    return d.waitUntil('the ' + view + ' labels', function () {
      return document.querySelector('#body-' + view + ' ' + ready);
    });
  }

  d.scenario('labels-sentence-case', function () {
    var labels = [];
    return openLabelView('traffic', '#traffic-groups thead th').then(function () {
      labels = labels.concat(viewLabels('traffic'));
      return openLabelView('config', '.cfgfact-label');
    }).then(function () {
      labels = labels.concat(viewLabels('config'));
      return openLabelView('doctor', '.doccount-label');
    }).then(function () {
      Array.prototype.forEach.call(document.querySelectorAll('#body-doctor details'), function (det) {
        det.open = true;
      });
      labels = labels.concat(viewLabels('doctor'));
      return { labels: labels };
    });
  });
})(window.routectlDriver);
