// ---- scenarios: every figure readable in full at the page's text size ----
//
// Test-only snippet injected after page_browser_driver.js. Once the view on
// screen has settled, `layout-check` walks every rendered element and
// reports what hides text: a box that cuts its text off (hidden overflow, or
// an ellipsis) and a scroller nobody can reach by keyboard. A truncated name
// is allowed when its full text is in its `title`. It lists every table
// scroller with the name it announces. It also reports any two
// text runs in one stat row that draw over each other, and how each
// Doctor fix command fits its box. The checks also run over planted
// controls, so a clean report is not a check that cannot fire.
//
// The fixtures carry small figures and short commands, which fit at any
// text size, so the answers are rewritten to the magnitudes a real ledger
// and a real Doctor report produce.
(function (d) {
  'use strict';

  var DIGIT = /[0-9]/;
  var SLACK_PX = 1;

  // What each checked view shows once its slowest sources have answered.
  var SETTLED_MARKER = {
    now: ['.kpigrid', '.glance .meter'],
    accounts: ['.acct-seat'],
    traffic: ['#traffic-groups'],
    models: ['#models-lanes'],
    config: ['.cfgstrip'],
    doctor: ['.docfix-text']
  };

  var LONG_FIX = 'log in at least one of this pool\'s accounts ' +
    '(`routectl login <provider> --label <label>`); requests to a model naming ' +
    'the pool are refused with `credential_unusable` until one member has a credential';
  var LONG_PROVIDER = 'provider-with-a-rather-long-configured-name';

  var WIDE_METRICS = {
    input_tokens: 2912345,
    output_tokens: 10234567,
    cache_read_billed: 1234567890,
    cache_read_present: 316,
    cache_write_tokens: 23456789,
    cache_write_present: 316,
    ttft_avg_ms: 11634,
    ttft_max_ms: 579412,
    throughput_tok_s: 584.2,
    ctx_peak: 449412,
    ctx_avg: 162345,
    stream_count: 7311,
    credential_sources: {
      managed_login: { requests: 316, estimated_cost_usd: 1234.56 }
    }
  };

  function widenMetrics(m) {
    Object.keys(WIDE_METRICS).forEach(function (k) { m[k] = WIDE_METRICS[k]; });
  }

  d.rewrite(function (url, text) {
    if (url.pathname === '/status/query') {
      var q = JSON.parse(text);
      var data = q.data || {};
      (data.groups || []).forEach(function (g) { widenMetrics(g.metrics); });
      if (data.totals) { widenMetrics(data.totals); }
      if (data.groups && data.groups[0]) { data.groups[0].label = LONG_PROVIDER; }
      return JSON.stringify(q);
    }
    if (url.pathname === '/status') {
      var agg = JSON.parse(text);
      var doctor = agg.panels.doctor.data;
      doctor.report.findings.forEach(function (f) {
        if (f.remediation) { f.remediation = LONG_FIX; }
      });
      return JSON.stringify(agg);
    }
    return text;
  });

  function addressView() {
    return location.hash.slice(1).split('?')[0];
  }

  function settled(view, markers) {
    return function () {
      var b = document.getElementById('body-' + view);
      return !!b && !b.querySelector('.skeleton') &&
        markers.every(function (m) { return !!b.querySelector(m); });
    };
  }

  function rendered(el) {
    return el.getClientRects().length > 0;
  }

  function ownText(el) {
    return el.textContent.replace(/\s+/g, ' ').trim();
  }

  function focusable(el) {
    return el.tabIndex >= 0 ||
      !!el.querySelector('a[href], button, input, select, textarea, summary, [tabindex]');
  }

  function describe(el) {
    return el.tagName.toLowerCase() + '.' + String(el.className).split(' ').join('.') +
      ' "' + ownText(el).slice(0, 80) + '"';
  }

  // The name assistive technology announces for `el`, from aria-labelledby
  // or aria-label: the two sources a scroller region can carry.
  function accessibleName(el) {
    var ids = (el.getAttribute('aria-labelledby') || '').split(/\s+/).filter(Boolean);
    if (ids.length) {
      return ids.map(function (id) {
        var ref = document.getElementById(id);
        return ref ? ownText(ref) : '';
      }).join(' ').trim();
    }
    return (el.getAttribute('aria-label') || '').trim();
  }

  // One table scroller as a keyboard and screen reader user meet it.
  function tableScroller(el) {
    var cap = el.querySelector('table > caption');
    return {
      id: el.id,
      self_focusable: el.tabIndex >= 0,
      role: el.getAttribute('role'),
      name: accessibleName(el),
      caption: cap ? ownText(cap) : null
    };
  }

  function scrollsSideways(el) {
    return /auto|scroll/.test(getComputedStyle(el).overflowX) &&
      el.scrollWidth > el.clientWidth + SLACK_PX;
  }

  // How `el` treats text it cannot fit: null when nothing is hidden, else
  // { kind, ... }. A scroller the keyboard can reach (axe
  // scrollable-region-focusable: the scroller or something inside it takes
  // focus) and a name whose full text is its own title or the title of the
  // box around it are allowed; anything else hides text. An inline box
  // reports no client width, so only boxes that clip are judged here; text
  // that spills out of a box shows up as a collision instead.
  function hiding(el) {
    var text = ownText(el);
    if (!text || el.classList.contains('sr-only')) { return null; }
    var cs = getComputedStyle(el);
    var overX = cs.overflowX !== 'visible' && el.scrollWidth > el.clientWidth + SLACK_PX;
    var overY = cs.overflowY !== 'visible' && el.scrollHeight > el.clientHeight + SLACK_PX;
    if (!overX && !overY) { return null; }
    var scrolls = (overX && /auto|scroll/.test(cs.overflowX)) ||
      (overY && /auto|scroll/.test(cs.overflowY));
    if (scrolls) {
      return focusable(el) ? null : { kind: 'unreachable-scroller', el: describe(el) };
    }
    var titled = el.closest('[title]');
    if (cs.textOverflow === 'ellipsis' && overX && titled &&
        titled.getAttribute('title') === el.textContent) {
      return { kind: 'titled-name', el: describe(el) };
    }
    return {
      kind: cs.textOverflow === 'ellipsis' ? 'ellipsis' : 'clipped',
      el: describe(el),
      digits: DIGIT.test(text)
    };
  }

  // A box whose text runs past the window's right edge, outside any scroller.
  // The page clips its own sideways overflow, so nothing else reports this.
  function offscreen(el) {
    if (!el.firstChild || el.firstChild.nodeType !== Node.TEXT_NODE) { return null; }
    if (el.getBoundingClientRect().right <= document.documentElement.clientWidth + SLACK_PX) {
      return null;
    }
    for (var a = el.parentElement; a; a = a.parentElement) {
      if (/auto|scroll/.test(getComputedStyle(a).overflowX)) { return null; }
    }
    return { kind: 'offscreen', el: describe(el), digits: DIGIT.test(ownText(el)) };
  }

  function textRects(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    return Array.prototype.slice.call(range.getClientRects()).filter(function (r) {
      return r.width > 0 && r.height > 0;
    });
  }

  function intersects(a, b) {
    return a.left < b.right - SLACK_PX && b.left < a.right - SLACK_PX &&
      a.top < b.bottom - SLACK_PX && b.top < a.bottom - SLACK_PX;
  }

  // Every label and value run in one stat row, against every other run in
  // that row: a pair whose drawn text shares pixels is a collision.
  function rowCollisions(row) {
    var runs = [];
    Array.prototype.forEach.call(row.querySelectorAll('.ustat-label, .ustat-value'), function (n) {
      textRects(n).forEach(function (r) { runs.push({ node: n, rect: r }); });
    });
    var hits = [];
    for (var i = 0; i < runs.length; i++) {
      for (var j = i + 1; j < runs.length; j++) {
        if (runs[i].node !== runs[j].node && intersects(runs[i].rect, runs[j].rect)) {
          hits.push(ownText(runs[i].node) + ' x ' + ownText(runs[j].node));
        }
      }
    }
    return { runs: runs.length, hits: hits };
  }

  function fixFit(el) {
    var cs = getComputedStyle(el);
    var hidden = el.scrollWidth > el.clientWidth + SLACK_PX;
    return {
      text: ownText(el),
      hidden_overflow: hidden && !(el.tabIndex >= 0 && /auto|scroll/.test(cs.overflowX)),
      box_inside_card: el.getBoundingClientRect().right <=
        el.closest('.docfinding').getBoundingClientRect().right + SLACK_PX
    };
  }

  // The checks over every rendered element under `root`. `tables` lists
  // every table scroller, drawn or not (a closed disclosure holds one);
  // `table_scrollers` the drawn ones too wide for their card.
  function audit(root) {
    var out = { inspected: 0, digit_elements: 0, hidden: [], titled_names: [], tables: [],
      table_scrollers: [], stat_rows: 0, stat_runs: 0, collisions: [], fixes: [] };
    Array.prototype.forEach.call(root.querySelectorAll('*'), function (el) {
      if (!rendered(el)) { return; }
      out.inspected += 1;
      if (DIGIT.test(el.textContent)) { out.digit_elements += 1; }
      var h = hiding(el) || offscreen(el);
      if (!h) { return; }
      (h.kind === 'titled-name' ? out.titled_names : out.hidden).push(h);
    });
    Array.prototype.forEach.call(root.querySelectorAll('.tablewrap'), function (el) {
      out.tables.push(tableScroller(el));
      if (rendered(el) && scrollsSideways(el)) { out.table_scrollers.push(tableScroller(el)); }
    });
    Array.prototype.forEach.call(root.querySelectorAll('.ucard-stats'), function (row) {
      if (!rendered(row)) { return; }
      var c = rowCollisions(row);
      out.stat_rows += 1;
      out.stat_runs += c.runs;
      out.collisions = out.collisions.concat(c.hits);
    });
    Array.prototype.forEach.call(root.querySelectorAll('.docfix-text'), function (el) {
      if (rendered(el)) { out.fixes.push(fixFit(el)); }
    });
    return out;
  }

  // The audit over the top bar, the view controls included.
  function auditChrome() {
    return audit(document.getElementById('topbar'));
  }

  // Planted cases the audit must catch, and one it must let through. Each
  // sits in its own box at a fixed width so its outcome does not depend on
  // the view around it.
  function controls(host) {
    var box = document.createElement('div');
    box.id = 'layout-controls';
    box.innerHTML =
      '<div class="ctl" id="ctl-ellipsis" style="width:3rem;overflow:hidden;' +
        'text-overflow:ellipsis;white-space:nowrap">123456789012345</div>' +
      '<div class="ctl" id="ctl-clipped" style="width:3rem;overflow:hidden;' +
        'white-space:nowrap">987654321098765</div>' +
      '<div class="ctl" id="ctl-titled" title="named-provider-with-a-long-name" ' +
        'style="width:3rem;overflow:hidden;text-overflow:ellipsis;' +
        'white-space:nowrap">named-provider-with-a-long-name</div>' +
      '<div class="ctl" id="ctl-scroller" style="width:3rem;overflow-x:auto;' +
        'white-space:pre">routectl login anthropic --label a</div>' +
      '<div class="ctl" id="ctl-offscreen" style="position:relative;' +
        'left:100vw">555555555555</div>' +
      '<div class="ctl" id="ctl-scroller-focus" tabindex="0" style="width:3rem;' +
        'overflow-x:auto;white-space:pre">routectl login anthropic --label a</div>' +
      '<div class="tablewrap" id="ctl-table-wrap" style="width:3rem">' +
        '<table><caption>Planted table</caption><tbody><tr>' +
        '<td style="white-space:nowrap">routectl-planted-table-cell</td>' +
        '</tr></tbody></table></div>' +
      '<div class="ucard-stats" style="display:grid;grid-template-columns:' +
        'repeat(2, 2rem);gap:0">' +
        '<div class="ustat"><span class="ustat-label" style="white-space:nowrap">' +
          'CACHE READ / WRITE</span></div>' +
        '<div class="ustat"><span class="ustat-label" style="white-space:nowrap">' +
          'TTFT AVG / MAX</span></div>' +
      '</div>';
    host.appendChild(box);
    var found = audit(box);
    host.removeChild(box);
    return found;
  }

  // The Config view's densest content is a priced model's detail row, which
  // is closed until opened.
  var PRICED_MODEL_TOGGLE = 'config-models-kglm-toggle';

  function openPricedModel() {
    var toggle = document.getElementById(PRICED_MODEL_TOGGLE);
    if (!toggle) { throw new Error('no element #' + PRICED_MODEL_TOGGLE); }
    if (toggle.getAttribute('aria-expanded') !== 'true') { toggle.click(); }
  }

  // ---- the verdict strip through an outage --------------------------------

  // A sentence as long as a real seat verdict, so the strip has to share its
  // line with the outage note and the link.
  var OUTAGE_VERDICT = {
    severity: 'degraded',
    text: 'seat-b (b): Not logged in, for 40 min',
    target: 'accounts'
  };

  var aggregateDown = false;
  var innerFetch = window.fetch;
  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    return innerFetch(input, init).then(function (resp) {
      if (aggregateDown && url.pathname === '/status') { throw new TypeError('Failed to fetch'); }
      return resp;
    });
  };

  function lineCount(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    var tops = {};
    Array.prototype.forEach.call(range.getClientRects(), function (r) {
      if (r.width > 0) { tops[Math.round(r.top)] = true; }
    });
    return Object.keys(tops).length;
  }

  d.scenario('layout-verdict-outage', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = OUTAGE_VERDICT;
      return JSON.stringify(agg);
    });
    var sentence = document.getElementById('verdict-text');
    var note = document.getElementById('verdict-note');
    return d.waitUntil('the served verdict', function () {
      return sentence.textContent === OUTAGE_VERDICT.text;
    }).then(function () {
      aggregateDown = true;
      return d.waitUntil('the outage note', function () {
        return !note.hidden && note.textContent.indexOf('cannot be reached') >= 0;
      }, 30000);
    }).then(function () {
      var banner = document.getElementById('banner');
      var textBox = sentence.getBoundingClientRect();
      return {
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        lead_width: document.querySelector('.verdict-lead').clientWidth,
        text_width: textBox.width,
        text_lines: lineCount(sentence),
        lead_rows_wrapped: Array.prototype.some.call(
          document.querySelector('.verdict-lead').children,
          function (child) {
            return rendered(child) && child.getBoundingClientRect().top >= textBox.bottom - SLACK_PX;
          }),
        note: note.textContent,
        link_text: document.getElementById('verdict-link').textContent,
        banner_hidden: banner.hidden,
        banner_text: banner.textContent
      };
    });
  });

  // ---- the top bar ----------------------------------------------------------

  // A verdict long enough to wrap past the two lines the verdict keeps room
  // for, at every supported width.
  var WRAPPING_VERDICT = {
    severity: 'degraded',
    text: 'pool seats: seat-a (a), seat-b (b), seat-c (c) and seat-d (d) are all ' +
      'logged out, so requests to every model that names the pool wait for the ' +
      'one seat left, and the fallback chain sends the rest to the API-key entry ' +
      'at API prices until a seat logs in again; the relay entry has refused ' +
      'its last three requests, the local entry has not answered for an hour, ' +
      'and two more models have no entry that can serve them at all',
    target: 'accounts'
  };

  // Room to scroll past, planted under the views so every setup can scroll
  // as far as the check needs whatever the fixtures draw.
  var SCROLL_ROOM_PX = 4000;
  var SCROLL_TO_PX = 2000;

  function box(id) {
    var r = document.getElementById(id).getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, height: r.height };
  }

  // The top bar's height and what scroll-padding-top resolves to, once the
  // observer has had two frames to answer a change.
  function barReading() {
    return new Promise(function (resolve) {
      requestAnimationFrame(function () { requestAnimationFrame(resolve); });
    }).then(function () {
      return {
        bar_height: box('topbar').height,
        scroll_padding: parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop),
        verdict_lines: lineCount(document.getElementById('verdict-text'))
      };
    });
  }

  // How the tab list's content fits its box up and down, and whether it
  // scrolls that way at all.
  function tabListFit() {
    var list = document.getElementById('tabbar');
    return {
      scroll_height: list.scrollHeight,
      client_height: list.clientHeight,
      overflow_y: getComputedStyle(list).overflowY
    };
  }

  d.scenario('layout-topbar-scrolled', function () {
    var view = addressView();
    return d.waitUntil('the view to settle', settled(view, SETTLED_MARKER[view])).then(function () {
      var room = document.createElement('div');
      room.style.height = SCROLL_ROOM_PX + 'px';
      document.querySelector('main').appendChild(room);
      window.scrollTo(0, SCROLL_TO_PX);
      return d.sleep(100);
    }).then(function () {
      return {
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        inner_width: window.innerWidth,
        scroll_y: window.scrollY,
        topbar: box('topbar'),
        verdict: box('verdict'),
        tabbar: box('tabbar'),
        topbar_position: getComputedStyle(document.getElementById('topbar')).position,
        tabbar_position: getComputedStyle(document.getElementById('tabbar')).position,
        tab_list: tabListFit(),
        controls_in_bar: document.getElementById('topbar').contains(document.getElementById('viewctl'))
      };
    });
  });

  // A tab click after the readings, so a run shows the page set up its tabs
  // whatever happened to the top bar's measuring.
  function tabsAnswer() {
    var tab = document.getElementById('tab-config');
    tab.click();
    return tab.getAttribute('aria-selected') === 'true';
  }

  d.scenario('layout-topbar-padding', function () {
    return topbarPadding(false);
  });

  // The same, with a window resize event before the wrapped reading: the
  // one cue a page without a ResizeObserver has to measure again.
  d.scenario('layout-topbar-padding-resized', function () {
    return topbarPadding(true);
  });

  function topbarPadding(resizeBeforeReading) {
    var wrapping = false;
    d.rewrite(function (url, text) {
      if (!wrapping || url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = WRAPPING_VERDICT;
      return JSON.stringify(agg);
    });
    var out = {};
    var sentence = document.getElementById('verdict-text');
    return d.waitUntil('the first verdict', function () {
      return document.getElementById('verdict-state').textContent !== '';
    }).then(barReading).then(function (first) {
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.inner_width = window.innerWidth;
      out.first = first;
      wrapping = true;
      return d.waitUntil('the wrapping verdict', function () {
        return sentence.textContent === WRAPPING_VERDICT.text;
      }, 30000);
    }).then(function () {
      if (resizeBeforeReading) { window.dispatchEvent(new Event('resize')); }
      return barReading();
    }).then(function (wrapped) {
      out.wrapped = wrapped;
      out.tabs_answer = tabsAnswer();
      out.observer = typeof window.ResizeObserver;
      out.reshaped_entries = window.routectlReshapedEntries || 0;
      return out;
    });
  }

  // ---- the top bar against the verdict's length --------------------------

  // Two verdicts that each fit on one line at 1024 px: a few words, and a
  // sentence as long as a busy day's.
  var SHORT_VERDICT = { severity: 'ok', text: 'All routes healthy', target: null };
  var LONG_VERDICT = {
    severity: 'degraded',
    text: 'sonnet-relay: Circuit open, for 4 min, retrying on the next request, ' +
      'and 4 more; 1 other item needs attention',
    target: 'models'
  };

  function controlsReading() {
    var sel = document.getElementById('range-trigger').getBoundingClientRect();
    var refresh = document.getElementById('refresh').getBoundingClientRect();
    var lead = document.querySelector('.verdict-lead');
    return {
      bar_height: box('topbar').height,
      verdict_lines: lineCount(document.getElementById('verdict-text')),
      lead_lines_tall: lead.getBoundingClientRect().height / parseFloat(getComputedStyle(lead).lineHeight),
      verdict_width: document.getElementById('verdict-text').getBoundingClientRect().width,
      picker: { left: sel.left, top: sel.top },
      refresh: { left: refresh.left, top: refresh.top }
    };
  }

  // The bar read under the short verdict, then under the long one.
  d.scenario('layout-topbar-verdicts', function () {
    var served = SHORT_VERDICT;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = served;
      return JSON.stringify(agg);
    });
    var sentence = document.getElementById('verdict-text');
    function showing(verdict) {
      return function () { return sentence.textContent === verdict.text; };
    }
    var out = {};
    return d.waitUntil('the short verdict', showing(SHORT_VERDICT)).then(function () {
      return d.sleep(100);
    }).then(function () {
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.inner_width = window.innerWidth;
      out.short = controlsReading();
      served = LONG_VERDICT;
      return d.waitUntil('the long verdict', showing(LONG_VERDICT), 30000);
    }).then(function () {
      return d.sleep(100);
    }).then(function () {
      out.long = controlsReading();
      return out;
    });
  });

  // ---- the view controls in one place ---------------------------------------

  // Where each control sits: its distance from the window's right edge and
  // its top over the tabs row's, with what the row held at the time.
  function controlsPlace() {
    var row = document.getElementById('tabrow').getBoundingClientRect();
    var tabs = document.getElementById('tabbar');
    var width = document.documentElement.clientWidth;
    var label = document.getElementById('poll-label');
    function place(id) {
      var r = document.getElementById(id).getBoundingClientRect();
      return { right_offset: width - r.right, top: r.top - row.top, left: r.left, width: r.width };
    }
    var badges = Array.prototype.filter.call(document.querySelectorAll('.tab-badge'), function (b) {
      return !b.hidden;
    }).map(function (b) { return b.textContent; });
    var dot = document.querySelector('#poll .poll-dot').getBoundingClientRect();
    var hovered = document.elementFromPoint(dot.left + dot.width / 2, dot.top + dot.height / 2);
    var hoverTitled = hovered && hovered.closest('[title]');
    return {
      parent: document.getElementById('viewctl').parentElement.id,
      bar_height: box('topbar').height,
      row_height: row.height,
      tabs: {
        right: tabs.getBoundingClientRect().right,
        scroll_width: tabs.scrollWidth,
        client_width: tabs.clientWidth,
        scroll_left: tabs.scrollLeft,
        mask: getComputedStyle(tabs).maskImage,
        fades_start: tabs.classList.contains('tabbar--more-start'),
        fades_end: tabs.classList.contains('tabbar--more-end')
      },
      poll: place('poll'),
      refresh: place('refresh'),
      slot: place('range-slot'),
      trigger: place('range-trigger'),
      poll_label: {
        text: label.textContent,
        hover_title: hoverTitled ? hoverTitled.getAttribute('title') : null,
        in_poll: !!(hovered && document.getElementById('poll').contains(hovered)),
        scroll_width: label.scrollWidth
      },
      slot_text: document.getElementById('range-slot').textContent,
      slot_fits: document.getElementById('range-slot').scrollWidth <=
        document.getElementById('range-slot').clientWidth,
      trigger_text: document.getElementById('range-trigger-text').textContent,
      trigger_windowless: document.getElementById('range-trigger').getAttribute('data-windowless'),
      badges: badges,
      verdict_lines: lineCount(document.getElementById('verdict-text'))
    };
  }

  // A count far past the fixtures', so the slot holds its longest form.
  var LONG_REQUESTS = 987654;

  // Attention tallies as the dense review case badges them (one digit on
  // Now and Doctor), ones of two digits there, and ones whose badges are
  // far wider, so the tab strip overflows at 720 px.
  var DENSE_TALLY = { broken: 2, degraded: 4 };
  var TWO_DIGIT_TALLY = { broken: 12, degraded: 30 };
  var WIDE_TALLY = { broken: 9000000, degraded: 9000000 };

  // The aggregate answer `agg` badged by `tally`: the first three model
  // rows degraded and the rest left as served; a null tally clears every
  // badge and sets every model row ok.
  function serveTally(agg, tally) {
    var attention = agg.panels.attention.data;
    attention.counts.broken = tally ? tally.broken : 0;
    attention.counts.degraded = tally ? tally.degraded : 0;
    agg.panels.models.data.rows.forEach(function (row, i) {
      if (!tally) { row.state = 'ok'; }
      else if (i < 3) { row.state = 'degraded'; }
    });
  }

  // The served state the controls are read under, step by step: a daemon
  // down from the start (the poll label reconnecting through the real
  // back-off), then up again with no badges, then the dense case's badges,
  // two-digit badges, a long count, a wrapping verdict, a windowless view,
  // badges too wide for the strip, the last tab focused and then the first.
  d.scenario('layout-controls-place', function () {
    var mode = { tally: null, verdict: SHORT_VERDICT, requests: null };
    aggregateDown = true;
    d.rewrite(function (url, text) {
      if (url.pathname === '/status/query') {
        if (mode.requests === null) { return text; }
        var q = JSON.parse(text);
        if (q.data && q.data.totals) { q.data.totals.requests = mode.requests; }
        return JSON.stringify(q);
      }
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = mode.verdict;
      serveTally(agg, mode.tally);
      return JSON.stringify(agg);
    });
    var label = document.getElementById('poll-label');
    var slot = document.getElementById('range-slot');
    var sentence = document.getElementById('verdict-text');
    var out = {};
    function badgesShown() { return controlsPlace().badges.length; }
    function settle() { return d.sleep(100); }
    return d.waitUntil('the reconnecting label', function () {
      return label.textContent.indexOf('Reconnecting') === 0 &&
        !!document.querySelector('#body-now .unavailable-msg');
    }, 30000).then(settle).then(function () {
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.inner_width = window.innerWidth;
      out.outage = controlsPlace();
      aggregateDown = false;
      return d.waitUntil('the recovered page', function () {
        return label.textContent.indexOf('Live') === 0 && badgesShown() === 0 &&
          sentence.textContent === SHORT_VERDICT.text && /^[0-9]+ req$/.test(slot.textContent);
      }, 30000);
    }).then(settle).then(function () {
      out.clean = controlsPlace();
      mode.tally = DENSE_TALLY;
      return d.waitUntil('numeric badges', function () {
        var shown = controlsPlace().badges;
        return shown.length >= 2 && shown.every(function (b) { return /^[0-9]+$/.test(b); });
      }, 30000);
    }).then(settle).then(function () {
      out.numeric = controlsPlace();
      mode.tally = TWO_DIGIT_TALLY;
      return d.waitUntil('two-digit badges', function () {
        return controlsPlace().badges.indexOf(String(TWO_DIGIT_TALLY.broken + TWO_DIGIT_TALLY.degraded)) >= 0;
      }, 30000);
    }).then(settle).then(function () {
      out.two_digit = controlsPlace();
      mode.requests = LONG_REQUESTS;
      return d.waitUntil('the long count', function () {
        return slot.textContent === '987.7K req';
      }, 30000);
    }).then(settle).then(function () {
      out.long_count = controlsPlace();
      mode.verdict = WRAPPING_VERDICT;
      return d.waitUntil('the long verdict', function () {
        return sentence.textContent === WRAPPING_VERDICT.text;
      }, 30000);
    }).then(settle).then(function () {
      out.long_verdict = controlsPlace();
      document.getElementById('tab-models').click();
      return d.waitUntil('the windowless view', function () {
        return slot.textContent === 'Current state';
      });
    }).then(settle).then(function () {
      out.windowless = controlsPlace();
      mode.tally = WIDE_TALLY;
      return d.waitUntil('the wide badges', function () {
        return controlsPlace().badges.indexOf(String(WIDE_TALLY.broken + WIDE_TALLY.degraded)) >= 0;
      }, 30000);
    }).then(settle).then(function () {
      out.wide_badges = controlsPlace();
      document.getElementById('tab-doctor').focus();
      return d.sleep(100);
    }).then(function () {
      var strip = document.getElementById('tabbar');
      var tabs = strip.getBoundingClientRect();
      var tab = document.getElementById('tab-doctor').getBoundingClientRect();
      out.focused_last_tab_in_view = tab.left >= tabs.left - SLACK_PX && tab.right <= tabs.right + SLACK_PX;
      out.focused = controlsPlace();
      document.getElementById('tab-now').focus();
      return d.sleep(100);
    }).then(function () {
      out.focused_first = controlsPlace();
      return out;
    });
  });

  // The page in a frame whose width crosses 80em while it runs: where the
  // frame's controls sit at 1400 px and again at 1000 px.
  var RESIZE_WIDTHS = [1400, 1000];

  // Two of `win`'s rendering updates later, so a media query change has
  // been evaluated and its listeners have run.
  function framesLater(win) {
    return new Promise(function (resolve) {
      win.requestAnimationFrame(function () { win.requestAnimationFrame(resolve); });
    }).then(function () { return d.sleep(100); });
  }

  d.scenario('layout-controls-resize', function () {
    if (window.top !== window) { return new Promise(function () {}); }
    var frame = document.createElement('iframe');
    frame.style.width = RESIZE_WIDTHS[0] + 'px';
    frame.style.height = '600px';
    frame.style.border = '0';
    frame.src = location.href;
    document.body.insertBefore(frame, document.body.firstChild);
    function framed() {
      var doc = frame.contentDocument;
      var row = doc.getElementById('tabrow').getBoundingClientRect();
      var width = doc.documentElement.clientWidth;
      function place(id) {
        var r = doc.getElementById(id).getBoundingClientRect();
        return { right_offset: width - r.right, top: r.top - row.top };
      }
      return {
        width: width,
        wide: frame.contentWindow.matchMedia('(min-width: 80em)').matches,
        parent: doc.getElementById('viewctl').parentElement.id,
        row_height: row.height,
        poll: place('poll'),
        refresh: place('refresh'),
        slot: place('range-slot'),
        trigger: place('range-trigger')
      };
    }
    var out = {};
    return d.waitUntil('the framed page', function () {
      var doc = frame.contentDocument;
      var text = doc && doc.getElementById('verdict-state');
      return !!text && text.textContent !== '';
    }, 30000).then(function () { return d.sleep(200); }).then(function () {
      out.wide = framed();
      frame.style.width = RESIZE_WIDTHS[1] + 'px';
      return framesLater(frame.contentWindow);
    }).then(function () {
      out.narrow = framed();
      return out;
    });
  });

  // The range picker opened from its button, a range picked from it, the
  // picker closed without a pick (focus still on a range, then focus already
  // gone from it as a click on a bare spot leaves it), kept under its button
  // while the verdict above grows, and closed by a step to a view without a
  // window.
  d.scenario('layout-range-popover', function () {
    var verdict = null;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status' || !verdict) { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = verdict;
      return JSON.stringify(agg);
    });
    var trigger = document.getElementById('range-trigger');
    var picker = document.getElementById('windowsel');
    function reopen() {
      trigger.click();
      return d.sleep(50);
    }
    function reading() {
      var t = trigger.getBoundingClientRect();
      var p = picker.getBoundingClientRect();
      return {
        open: picker.matches(':popover-open'),
        expanded: trigger.getAttribute('aria-expanded'),
        focused: document.activeElement ? (document.activeElement.id ||
          document.activeElement.getAttribute('data-window')) : null,
        trigger_text: document.getElementById('range-trigger-text').textContent,
        below: p.top - t.bottom,
        right_gap: t.right - p.right,
        trigger_top: t.top,
        hash: location.hash
      };
    }
    var out = { popover: picker.getAttribute('popover'), target: trigger.getAttribute('popovertarget') };
    return d.waitUntil('the first verdict', function () {
      return document.getElementById('verdict-state').textContent !== '';
    }).then(function () {
      out.closed = reading();
      trigger.click();
      return d.sleep(50);
    }).then(function () {
      out.opened = reading();
      picker.querySelector('[data-window="week"]').click();
      return d.sleep(50);
    }).then(function () {
      out.picked = reading();
      trigger.click();
      return d.sleep(50);
    }).then(function () {
      out.reopened = reading();
      picker.hidePopover();
      return d.sleep(50);
    }).then(function () {
      out.dismissed = reading();
      return reopen();
    }).then(function () {
      document.activeElement.blur();
      out.blurred_to = document.activeElement === document.body ? 'body' : document.activeElement.id;
      picker.hidePopover();
      return d.sleep(50);
    }).then(function () {
      out.bare_dismissed = reading();
      return reopen();
    }).then(function () {
      out.before_grow = reading();
      verdict = WRAPPING_VERDICT;
      return d.waitUntil('the long verdict', function () {
        return document.getElementById('verdict-text').textContent === WRAPPING_VERDICT.text;
      }, 30000);
    }).then(function () { return framesLater(window); }).then(function () {
      out.grown = reading();
      location.hash = '#models';
      return d.waitUntil('the windowless view', function () {
        return trigger.disabled;
      }, 30000);
    }).then(function () { return d.sleep(50); }).then(function () {
      out.windowless = reading();
      return out;
    });
  });

  // How long the first /status answer is held: long enough that the page
  // paints its start-up state first, as a real load does before the daemon
  // answers.
  var FIRST_ANSWER_HOLD_MS = 500;

  // The side of one cell of the grid a shift's moved area is counted on.
  var SHIFT_CELL_PX = 4;

  // An element's layout box in the viewport, from the offset chain: like
  // Chrome's layout-shift score it leaves out transforms, so an entrance
  // that slides a node in is not a shift.
  function layoutBox(node) {
    var left = 0, top = 0;
    for (var n = node; n; n = n.offsetParent) { left += n.offsetLeft; top += n.offsetTop; }
    left -= window.scrollX;
    top -= window.scrollY;
    return { left: left, top: top, right: left + node.offsetWidth, bottom: top + node.offsetHeight };
  }

  // A layout-shift score computed from the page's geometry rather than read
  // from layout-shift entries, which under virtual time come and go with
  // the host's frame timing: whether a state change gets a frame of its own
  // decides whether Chrome reports it. Every state the page leaves in place
  // after a task (a MutationObserver callback, so before the next frame
  // could draw it) is compared with the one before, as Chrome scores a
  // frame: an element that moved, did not merely move with its parent, and
  // was in the viewport before or after, adds its old and new boxes inside
  // the viewport to the moved area; the
  // state's score is that area's share of the viewport times the longest
  // move over the viewport's larger side. Returns the running sum and the
  // states that scored.
  function pageShiftScorer() {
    var seen = new Map();
    var states = [];
    var sum = 0;
    function boxes() {
      var now = new Map();
      Array.prototype.forEach.call(document.body.querySelectorAll('*'), function (node) {
        if (!(node instanceof HTMLElement) || !node.offsetWidth || !node.offsetHeight) { return; }
        now.set(node, layoutBox(node));
      });
      return now;
    }
    function delta(node, now) {
      var was = seen.get(node), is = now.get(node);
      return (was && is) ? { x: is.left - was.left, y: is.top - was.top } : null;
    }
    function movedOnItsOwn(node, now) {
      var d = delta(node, now);
      if (!d || Math.max(Math.abs(d.x), Math.abs(d.y)) < 1) { return false; }
      var p = node.parentElement && delta(node.parentElement, now);
      return !p || Math.abs(p.x - d.x) >= 1 || Math.abs(p.y - d.y) >= 1;
    }
    function measure() {
      var vw = document.documentElement.clientWidth, vh = document.documentElement.clientHeight;
      function inView(r) { return r.bottom > 0 && r.top < vh && r.right > 0 && r.left < vw; }
      var cols = Math.ceil(vw / SHIFT_CELL_PX), rows = Math.ceil(vh / SHIFT_CELL_PX);
      var grid = new Uint8Array(cols * rows);
      var now = boxes();
      var distance = 0, moved = [];
      function mark(r) {
        var c0 = Math.max(0, Math.floor(r.left / SHIFT_CELL_PX));
        var c1 = Math.min(cols, Math.ceil(r.right / SHIFT_CELL_PX));
        var r0 = Math.max(0, Math.floor(r.top / SHIFT_CELL_PX));
        var r1 = Math.min(rows, Math.ceil(r.bottom / SHIFT_CELL_PX));
        for (var y = r0; y < r1; y++) { grid.fill(1, y * cols + c0, Math.max(y * cols + c0, y * cols + c1)); }
      }
      now.forEach(function (r, node) {
        var was = seen.get(node);
        if (!was || (!inView(was) && !inView(r)) || !movedOnItsOwn(node, now)) { return; }
        var d = delta(node, now);
        distance = Math.max(distance, Math.max(Math.abs(d.x), Math.abs(d.y)) / Math.max(vw, vh));
        mark(was);
        mark(r);
        moved.push(describe(node) + ' ' + Math.round(was.left) + ',' + Math.round(was.top) +
          ' -> ' + Math.round(r.left) + ',' + Math.round(r.top));
      });
      seen = now;
      if (!moved.length) { return; }
      var area = grid.reduce(function (a, c) { return a + c; }, 0) / grid.length;
      var value = area * distance;
      sum += value;
      states.push({ value: value, moved: moved });
    }
    var observer = new MutationObserver(measure);
    return {
      start: function () {
        seen = boxes();
        observer.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
      },
      stop: function () { observer.disconnect(); measure(); return { sum: sum, states: states }; }
    };
  }

  // The scorer over a planted shift no load makes: a block as tall as the
  // viewport sits above a short probe, so the probe starts below the fold;
  // removing the block pulls the probe into view.
  d.scenario('layout-shift-scorer-into-view', function () {
    return d.waitUntil('the view to settle', settled('now', SETTLED_MARKER.now)).then(function () {
      var main = document.querySelector('main');
      var block = document.createElement('div');
      block.style.height = (document.documentElement.clientHeight * 2) + 'px';
      var probe = document.createElement('div');
      probe.textContent = 'probe';
      main.insertBefore(probe, main.firstChild);
      main.insertBefore(block, probe);
      var scorer = pageShiftScorer();
      scorer.start();
      var before = layoutBox(probe).top;
      main.removeChild(block);
      var scored = scorer.stop();
      return {
        probe_top: { before: before, after: layoutBox(probe).top },
        viewport_h: document.documentElement.clientHeight,
        sum: scored.sum,
        shifts: scored.states
      };
    });
  });

  // Every layout shift from the page's start-up state, scored by
  // pageShiftScorer once the view has settled and taken two more /status
  // answers, with the verdict read as the held first answer is handed over
  // (the start-up text) and at the end, and the top of the view's first
  // section in the start-up state and at the end. The start-up state is the
  // page as its own DOMContentLoaded handler leaves it, the first one a
  // browser draws.
  d.scenario('layout-shift-on-load', function () {
    var held = false;
    d.hold(function (url) {
      if (held || url.pathname !== '/status') { return 0; }
      held = true;
      return FIRST_ANSWER_HOLD_MS;
    });
    var sentence = document.getElementById('verdict-text');
    var startUp = null;
    d.rewrite(function (url, text, n) {
      if (url.pathname === '/status' && n === 0) {
        startUp = { text: sentence.textContent, verdict_lines: lineCount(sentence) };
      }
      return text;
    });
    var scorer = pageShiftScorer();
    var view = addressView();
    var body = document.getElementById('body-' + view);
    function viewTop() {
      var first = body.querySelector('.view-section');
      return first ? layoutBox(first).top : null;
    }
    var startTop = null;
    var started = new Promise(function (resolve) {
      document.addEventListener('DOMContentLoaded', function () {
        startTop = viewTop();
        scorer.start();
        resolve();
      });
    });
    return started.then(function () {
      return d.waitUntil('the view to settle', settled(view, SETTLED_MARKER[view]));
    }).then(function () {
      return d.waitFor('/status', 2);
    }).then(function () {
      var scored = scorer.stop();
      return {
        view: view,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        inner_width: window.innerWidth,
        start_up: startUp,
        settled: { text: sentence.textContent, verdict_lines: lineCount(sentence) },
        view_top: { start_up: startTop, settled: viewTop() },
        sum: scored.sum,
        shifts: scored.states
      };
    });
  });

  // The source each checked view's first head belongs to.
  var HEAD_SOURCE = { now: 'query_series', config: 'config', doctor: 'doctor' };

  // The node that holds the head and the card of `source` on the view in the
  // address: the section itself, or the one card around Doctor's rows.
  function headedSection(source) {
    return source === 'doctor' ? document.getElementById('doctor-report')
      : document.querySelector('#body-' + addressView() + ' [data-source="' + source + '"]');
  }

  // The head of the section reading `source` on the view in the address:
  // its title text and its layout top, or null before it is drawn.
  function sectionHeadReading(source) {
    var section = headedSection(source);
    var title = section && section.querySelector('.card-title');
    return title ? { text: title.textContent, top: layoutBox(title).top } : null;
  }

  // The first head of the view's section, read while the section shows a
  // card in its place and once it has its answer. Config and Now's
  // Providers are read over their loading card (the first /status answer,
  // or the series QUERY, held). The Doctor report's loading card is never
  // drawn, as it waits hidden under the attention section, so its head is read
  // over its failure card: the first answer reports the doctor panel
  // unavailable and the next one serves it, without findings, which stand
  // above the report.
  d.scenario('layout-head-across-load', function () {
    var view = addressView();
    var source = HEAD_SOURCE[view];
    var held = false;
    d.hold(function (url, init) {
      var series = init && typeof init.body === 'string' && init.body.indexOf('bucket') >= 0;
      var first = view === 'now' ? series : (view === 'config' && url.pathname === '/status');
      if (held || !first) { return 0; }
      held = true;
      return FIRST_ANSWER_HOLD_MS;
    });
    if (view === 'doctor') {
      d.rewrite(function (url, text, n) {
        if (url.pathname !== '/status') { return text; }
        var agg = JSON.parse(text);
        var panel = agg.panels.doctor;
        var report = panel.data.report;
        report.findings = report.findings.filter(function (f) { return f.status === 'Pass'; });
        if (n === 0) {
          agg.panels.doctor = { schema_version: panel.schema_version, as_of: panel.as_of, unavailable: 'probe_down' };
        }
        return JSON.stringify(agg);
      });
    }
    var out = {};
    function sectionNode() {
      return headedSection(source);
    }
    function readCard() {
      var section = sectionNode();
      var card = section && !section.hidden &&
        section.querySelector('.skeleton, .unavailable-msg');
      if (!out.card && card) {
        out.card = sectionHeadReading(source);
        out.card_kind = card.className;
      }
      return out.card;
    }
    var observer = new MutationObserver(readCard);
    document.addEventListener('DOMContentLoaded', function () {
      readCard();
      observer.observe(document.body, { subtree: true, childList: true, attributes: true });
    });
    return d.waitUntil('a head over a card', readCard).then(function () {
      observer.disconnect();
      return d.waitUntil('the answered section', function () {
        var section = sectionNode();
        return section && !section.querySelector('.skeleton, .unavailable-msg');
      });
    }).then(function () {
      out.answered = sectionHeadReading(source);
      return out;
    });
  });

  // ---- the tabs row across a view switch -----------------------------------

  // The tabs row's top on Now, under a verdict that links to Models and
  // wraps at the narrow and doubled-text setups, and on Models right after
  // its tab is clicked, where the strip drops that link.
  d.scenario('layout-tabs-across-switch', function () {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.verdict = LONG_VERDICT;
      return JSON.stringify(agg);
    });
    var link = document.getElementById('verdict-link');
    var tabs = document.getElementById('tabbar');
    var out = {};
    return d.waitUntil('the verdict link', function () {
      return !!link.querySelector('a');
    }, 30000).then(function () {
      return d.sleep(100);
    }).then(function () {
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.inner_width = window.innerWidth;
      out.now = {
        tabs_top: tabs.getBoundingClientRect().top,
        link: link.textContent,
        verdict_lines: lineCount(document.getElementById('verdict-text'))
      };
      document.getElementById('tab-models').click();
      out.models = { tabs_top: tabs.getBoundingClientRect().top, link: link.textContent };
      return out;
    });
  });

  // ---- the config path at the row's width ---------------------------------

  // Longer than one row at 1440 px, with named segments of many lengths.
  var LONG_CONFIG_PATH = '/home/operator-with-a-long-account-name/.config/routectl/' +
    'profiles/a-rather-long-profile-directory-name/nested/another-level-of-folders/' +
    'with-some-more-depth/and-a-segment-that-is-quite-long-on-its-own/x/' +
    'the-last-folder-before-the-file/one-more/and-again-one-more/config.toml';

  // The same shape as a Windows path: backslashes, and a drive letter.
  var LONG_WINDOWS_CONFIG_PATH = 'C:\\Users\\operator-with-a-long-account-name\\AppData\\' +
    'Roaming\\routectl\\profiles\\a-rather-long-profile-directory-name\\nested\\' +
    'another-level-of-folders\\with-some-more-depth\\' +
    'and-a-segment-that-is-quite-long-on-its-own\\x\\the-last-folder-before-the-file\\' +
    'one-more\\and-again-one-more\\config.toml';

  // Each character of `el`'s text with the top of the line it is drawn on.
  function charTops(el) {
    var walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    var out = [];
    var range = document.createRange();
    for (var node = walker.nextNode(); node; node = walker.nextNode()) {
      for (var i = 0; i < node.data.length; i++) {
        range.setStart(node, i);
        range.setEnd(node, i + 1);
        var r = range.getBoundingClientRect();
        out.push({ ch: node.data.charAt(i), top: Math.round(r.top) });
      }
    }
    return out;
  }

  // Every place the text moves to a new line, as the characters either side.
  function lineBreaks(chars) {
    var breaks = [];
    for (var i = 1; i < chars.length; i++) {
      if (chars[i].top > chars[i - 1].top + SLACK_PX) {
        breaks.push(chars[i - 1].ch + '|' + chars[i].ch);
      }
    }
    return breaks;
  }

  // The config path: the strip's one fact without a label, under the
  // section's own head.
  function pathValue(strip) {
    var found = strip.querySelector('.cfgfact--path .cfgfact-value');
    if (!found) { throw new Error('no config path in the strip'); }
    return found;
  }

  // Serves `path` as the config file and reads how the strip draws it.
  function configPathLayout(path) {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.config.data.source.config_path = path;
      return JSON.stringify(agg);
    });
    return d.waitUntil('the long path', function () {
      var strip = document.querySelector('#body-config .cfgstrip');
      return strip && pathValue(strip).textContent === path && strip;
    }).then(function (strip) {
      var value = pathValue(strip);
      var fact = value.closest('.cfgfact');
      var range = document.createRange();
      range.selectNodeContents(value);
      var selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      var selected = selection.toString();
      selection.removeAllRanges();
      var chars = charTops(value);
      var lines = {};
      chars.forEach(function (c) { lines[c.top] = true; });
      var others = Array.prototype.filter.call(strip.querySelectorAll('.cfgfact'),
        function (f) { return f !== fact; });
      return {
        inner_width: window.innerWidth,
        wire: path,
        text: value.textContent,
        selected: selected,
        title: value.getAttribute('title'),
        lines: Object.keys(lines).length,
        breaks: lineBreaks(chars),
        cut: value.scrollWidth > value.clientWidth + SLACK_PX,
        right_inside_strip: value.getBoundingClientRect().right <=
          strip.getBoundingClientRect().right + SLACK_PX,
        row_to_itself: others.every(function (f) {
          var a = f.getBoundingClientRect();
          var b = fact.getBoundingClientRect();
          return a.top >= b.bottom - SLACK_PX || a.bottom <= b.top + SLACK_PX;
        }),
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth
      };
    });
  }

  d.scenario('layout-config-path', function () {
    return configPathLayout(LONG_CONFIG_PATH);
  });

  d.scenario('layout-config-path-windows', function () {
    return configPathLayout(LONG_WINDOWS_CONFIG_PATH);
  });

  // The pieces the page cuts each of the test's paths into, once the page
  // has drawn an answer; the test patches the page to publish its splitter
  // and the paths.
  d.scenario('layout-config-path-pieces', function () {
    return d.waitFor('/status', 1).then(function () {
      return window.routectlPathPieceInputs.map(function (path) {
        return window.routectlPathPieces(path);
      });
    });
  });

  // ---- a window's reset under its bar ---------------------------------------

  // Every window resets eight days out, the longest form the reset takes
  // (weekday, date, time and span), so each reset is as wide as it gets.
  var RESET_WINDOWS = {
    now: { row: '.meter', bar: '.meter-bar', reset: '.meter-reset', card: '.glance-pool' },
    accounts: { row: '.meter', bar: '.meter-bar', reset: '.meter-reset', card: '.acct-win' }
  };

  function boxOf(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, top: r.top, bottom: r.bottom };
  }

  function resetFit(row, parts) {
    var bar = row.querySelector(parts.bar);
    var reset = row.querySelector(parts.reset);
    var card = row.closest(parts.card);
    var resetBox = boxOf(reset);
    var cardBox = boxOf(card);
    var barBox = boxOf(bar);
    return {
      text: ownText(reset),
      overlaps_bar: intersects(resetBox, barBox),
      below_bar: resetBox.top >= barBox.bottom - SLACK_PX,
      starts_under_bar: Math.abs(resetBox.left - barBox.left) <= SLACK_PX,
      inside_card: resetBox.left >= cardBox.left - SLACK_PX && resetBox.right <= cardBox.right + SLACK_PX,
      bar_inside_card: barBox.left >= cardBox.left - SLACK_PX && barBox.right <= cardBox.right + SLACK_PX,
      bar_width: Math.round(barBox.right - barBox.left),
      hidden: hiding(reset) || offscreen(reset)
    };
  }

  // A reset drawn over a bar, which the overlap test must report.
  function plantedOverlap(host, parts) {
    var row = host.querySelector(parts.row);
    var reset = row.querySelector(parts.reset);
    var bar = row.querySelector(parts.bar);
    var copy = reset.cloneNode(true);
    copy.style.position = 'fixed';
    var barBox = boxOf(bar);
    copy.style.left = barBox.left + 'px';
    copy.style.top = (barBox.top - 4) + 'px';
    document.body.appendChild(copy);
    var hit = intersects(boxOf(copy), barBox);
    copy.remove();
    return hit;
  }

  d.scenario('layout-resets', function () {
    var view = addressView();
    var parts = RESET_WINDOWS[view];
    if (!parts) { throw new Error('no reset parts for view ' + view); }
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var now = Date.parse(agg.panels.accounts.as_of);
      agg.panels.accounts.data.accounts.forEach(function (row) {
        (row.windows || []).forEach(function (w) {
          w.started = 'yes';
          w.reset_at_ms = now + 8 * 24 * 3600000;
        });
      });
      return JSON.stringify(agg);
    });
    return d.waitUntil('the windows', function () {
      var b = document.getElementById('body-' + view);
      return !!b && !!b.querySelector(parts.reset);
    }).then(function () {
      var body = document.getElementById('body-' + view);
      var rows = Array.prototype.filter.call(body.querySelectorAll(parts.row), rendered);
      return {
        view: view,
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        fits: rows.map(function (row) { return resetFit(row, parts); }),
        planted_overlap_seen: plantedOverlap(body, parts)
      };
    });
  });

  d.scenario('layout-check', function () {
    var view = addressView();
    var marker = SETTLED_MARKER[view];
    if (!marker) { throw new Error('no settle marker for view ' + view); }
    return d.waitUntil('the view to settle', settled(view, marker)).then(function () {
      if (view === 'config') { openPricedModel(); }
      return d.waitFor('/status', 1);
    }).then(function () {
      var body = document.getElementById('body-' + view);
      var out = {
        view: view,
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        strip: auditChrome(),
        body: audit(body),
        controls: controls(body),
        glance_meters: body.querySelectorAll('.glance .meter').length,
        config_open_details: body.querySelectorAll('#config-models tr.detail-row:not([hidden])').length,
        config_pool_members: body.querySelectorAll('#config-pools .cfgpool-member').length,
        traffic_rows: body.querySelectorAll('#traffic-groups tr.exp-row').length
      };
      return out;
    });
  });

  // ---- the tabs row's spacing across widths --------------------------------

  // The window widths the spacing is read at, one frame resized through
  // them in turn: 720 to 1440 px in 20 px steps.
  var SPACING_SWEEP = { from: 720, to: 1440, step: 20 };
  // A timer, not two frames: an animation frame in the frame waits seconds
  // of virtual time. The spacing is CSS alone; a reading lays the frame out.
  var SPACING_SETTLE_MS = 50;

  function badgesTwoDigit(doc) {
    return Array.prototype.filter.call(doc.querySelectorAll('.tab-badge'), function (b) {
      return !b.hidden && /^[0-9]{2}$/.test(b.textContent);
    }).length >= 2;
  }

  // Where a tab's label is drawn: from its text's first glyph to the end
  // of its badge, or of its text when no badge shows.
  function labelSpan(tab) {
    var text = Array.prototype.filter.call(tab.childNodes, function (n) {
      return n.nodeType === Node.TEXT_NODE && n.textContent.trim() !== '';
    })[0];
    var range = tab.ownerDocument.createRange();
    range.selectNodeContents(text);
    var glyphs = Array.prototype.filter.call(range.getClientRects(), function (r) {
      return r.width > 0;
    });
    var badge = tab.querySelector('.tab-badge');
    var end = badge && !badge.hidden ? badge.getBoundingClientRect().right
      : Math.max.apply(null, glyphs.map(function (r) { return r.right; }));
    return { left: Math.min.apply(null, glyphs.map(function (r) { return r.left; })), right: end };
  }

  // The tabs row's spacing in `doc`: each tab's side padding, the strip's
  // gap, the distance from one tab's label end to the next one's start, the
  // controls' left padding and the room from the last tab's box to the poll
  // dot, with where the first label starts against the view's content edge,
  // how much room the strip has past its tabs, and where the controls sit.
  function tabSpacing(doc) {
    var win = doc.defaultView;
    var strip = doc.getElementById('tabbar');
    var row = doc.getElementById('tabrow');
    var ctl = doc.getElementById('viewctl');
    var tabs = Array.prototype.slice.call(strip.querySelectorAll('[role="tab"]'));
    var spans = tabs.map(labelSpan);
    var pane = doc.getElementById('pane-now');
    var width = doc.documentElement.clientWidth;
    var rowBox = row.getBoundingClientRect();
    function place(id) {
      var r = doc.getElementById(id).getBoundingClientRect();
      return { right_offset: width - r.right, top: r.top - rowBox.top };
    }
    var natural = ctl.style.width;
    ctl.style.width = 'min-content';
    var controlsLeast = ctl.getBoundingClientRect().width;
    ctl.style.width = natural;
    return {
      inner_width: win.innerWidth,
      tab_pad: tabs.map(function (t) {
        var cs = win.getComputedStyle(t);
        return [parseFloat(cs.paddingLeft), parseFloat(cs.paddingRight)];
      }),
      gap: parseFloat(win.getComputedStyle(strip).columnGap),
      label_gaps: spans.slice(1).map(function (s, i) { return s.left - spans[i].right; }),
      first_label_left: spans[0].left,
      content_left: pane.getBoundingClientRect().left + parseFloat(win.getComputedStyle(pane).paddingLeft),
      poll_floor: parseFloat(win.getComputedStyle(ctl).paddingLeft),
      poll_room: doc.querySelector('#poll .poll-dot').getBoundingClientRect().left -
        tabs[tabs.length - 1].getBoundingClientRect().right,
      strip_overflows: strip.scrollWidth > strip.clientWidth,
      strip_spare: row.clientWidth - strip.scrollWidth - controlsLeast,
      badges: Array.prototype.filter.call(strip.querySelectorAll('.tab-badge'), function (b) {
        return !b.hidden;
      }).map(function (b) { return b.textContent; }),
      poll: place('poll'),
      refresh: place('refresh'),
      slot: place('range-slot'),
      trigger: place('range-trigger')
    };
  }

  function servedTwoDigit() {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      serveTally(agg, TWO_DIGIT_TALLY);
      return JSON.stringify(agg);
    });
  }

  // The spacing read in the window itself, with two-digit badges.
  d.scenario('layout-tab-spacing', function () {
    servedTwoDigit();
    return d.waitUntil('two-digit badges', function () {
      return badgesTwoDigit(document);
    }, 30000).then(function () { return d.sleep(100); }).then(function () {
      var out = tabSpacing(document);
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      return out;
    });
  });

  // The spacing read in a frame resized through the sweep's widths, with
  // two-digit badges, one reading per width.
  d.scenario('layout-tab-spacing-sweep', function () {
    // Before the frame guard: the framed copy is the page the sweep reads.
    servedTwoDigit();
    if (window.top !== window) { return new Promise(function () {}); }
    var frame = document.createElement('iframe');
    frame.style.width = SPACING_SWEEP.from + 'px';
    frame.style.height = '600px';
    frame.style.border = '0';
    frame.src = location.href;
    document.body.insertBefore(frame, document.body.firstChild);
    var out = {
      root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
      inner_width: window.innerWidth,
      sweep: []
    };
    function readFrom(width) {
      if (width > SPACING_SWEEP.to) { return out; }
      frame.style.width = width + 'px';
      return d.sleep(SPACING_SETTLE_MS).then(function () {
        out.sweep.push(tabSpacing(frame.contentDocument));
        return readFrom(width + SPACING_SWEEP.step);
      });
    }
    return d.waitUntil('the framed page with two-digit badges', function () {
      var doc = frame.contentDocument;
      return !!doc && !!doc.getElementById('tabbar') && badgesTwoDigit(doc);
    }, 30000).then(function () { return d.sleep(200); }).then(function () {
      return readFrom(SPACING_SWEEP.from);
    });
  });
})(window.routectlDriver);

// ---- scenario: the headings a screen reader walks on every view ------------
(function (d) {
  'use strict';

  function headings() {
    return Array.prototype.filter.call(document.querySelectorAll('h1, h2, h3, h4, h5, h6'), function (h) {
      return h.getClientRects().length > 0;
    }).map(function (h) {
      var r = h.getBoundingClientRect();
      return { level: Number(h.tagName.slice(1)), text: h.textContent, hidden: r.width <= 1 && r.height <= 1 };
    });
  }

  d.scenario('layout-headings', function () {
    var out = {};
    var step = Promise.resolve();
    ['now', 'accounts', 'traffic', 'models', 'config', 'doctor'].forEach(function (view) {
      step = step.then(function () {
        document.getElementById('tab-' + view).click();
        return d.waitUntil('the ' + view + ' view', function () {
          var body = document.getElementById('body-' + view);
          return body.querySelector('h2') && !body.querySelector('.skeleton');
        }, 30000);
      }).then(function () {
        Array.prototype.forEach.call(document.querySelectorAll('#body-' + view + ' .exp-btn[aria-expanded="false"]'),
          function (btn) { btn.click(); });
        out[view] = headings();
      });
    });
    return step.then(function () { return out; });
  });
})(window.routectlDriver);
