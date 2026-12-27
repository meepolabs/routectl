// ---- scenarios: the problem list and the report ----------------------------
//
// Test-only snippet injected after page_browser_driver.js. The panel a test
// supplies arrives as `window.routectlProblems`, set by a snippet ahead of
// this one; without it the harness's own answer is used. No scenario opens
// the report's link: a click on it is caught in the capture phase, its
// address kept and its default action refused.
(function (d) {
  'use strict';

  var state = { panel: window.routectlProblems || null, status: 200 };
  var opened = [];

  document.addEventListener('click', function (e) {
    var link = e.target.closest ? e.target.closest('a') : null;
    if (!link || link.origin === location.origin) { return; }
    e.preventDefault();
    opened.push({ href: link.href, target: link.target, rel: link.rel });
  }, true);
  window.open = function (url) { opened.push({ href: String(url), target: 'window.open' }); return null; };

  d.rewrite(function (url, text) {
    if (url.pathname !== '/status/problems') { return text; }
    if (state.panel) { return JSON.stringify(state.panel); }
    state.served = text;
    return text;
  });
  // The status of an answer cannot be rewritten, so a refused read is made
  // here.
  var pageFetch = window.fetch;
  window.fetch = function (input, init) {
    var isProblems = new URL(String(input), location.href).pathname === '/status/problems';
    return pageFetch(input, init).then(function (resp) {
      return isProblems && state.status !== 200 ? new Response('', { status: state.status }) : resp;
    });
  };

  function byId(id) { return document.getElementById(id); }
  // What the opacity of a node and of everything around it comes to.
  function shownOpacity(node) {
    var shown = 1;
    for (var n = node; n; n = n.parentElement) { shown *= parseFloat(getComputedStyle(n).opacity); }
    return shown;
  }
  // The WCAG contrast of two opaque `rgb()` colors.
  function contrast(a, b) {
    var light = [a, b].map(function (color) {
      var parts = color.match(new RegExp('[0-9]+', 'g')).map(function (n) {
        var c = n / 255;
        return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
      });
      return 0.2126 * parts[0] + 0.7152 * parts[1] + 0.0722 * parts[2] + 0.05;
    });
    return Math.max(light[0], light[1]) / Math.min(light[0], light[1]);
  }
  // The list's own section: the last of the two that read this source.
  function section() {
    var all = document.querySelectorAll('#body-doctor [data-source="problems"]');
    return all[all.length - 1] || null;
  }
  function textOf(node) { return node ? node.textContent : null; }
  function texts(root, sel) {
    return Array.prototype.map.call(root.querySelectorAll(sel), function (n) { return n.textContent; });
  }

  // A pane fades in and slides up. Headless Chrome may render no frame of
  // that before the first reading, so it is ended here rather than awaited.
  function endPaneEntrance(node) {
    node.closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
  }

  function waitForList() {
    return d.waitUntil('the problem list', function () {
      var s = section();
      return s && !s.hidden && s.querySelector('.problems-card') && s;
    }).then(function (s) { endPaneEntrance(s); return s; });
  }

  function rowsOf(tableId) {
    var table = byId(tableId);
    if (!table) { return null; }
    var heads = texts(table, 'thead th');
    return Array.prototype.map.call(table.querySelectorAll('tbody tr'), function (tr) {
      var out = { id: tr.id, words: textOf(tr.querySelector('.problem-words')),
        kind: textOf(tr.querySelector('.problem-kind')), note: textOf(tr.querySelector('.problem-note')) };
      Array.prototype.forEach.call(tr.children, function (cell, i) { out[heads[i]] = cell.textContent; });
      return out;
    });
  }

  function list() {
    var s = section();
    var limits = byId('doctor-limits');
    return {
      text: s.textContent,
      titles: texts(s, '.card-title'),
      hint: textOf(s.querySelector('.card-hint')),
      problems: rowsOf('doctor-problems'),
      limits: rowsOf('doctor-known-limits'),
      limits_open: limits ? limits.open : null,
      limits_summary: limits ? limits.querySelector('summary').textContent : null,
      notes: texts(s, '.problems-note'),
      scope: textOf(s.querySelector('.card-head + .problems-body > .problems-scope:first-child')),
      code_elements: s.querySelectorAll('script, img, b, iframe').length
    };
  }

  // The report as shown: each field's id and text, and the link beside it,
  // taken apart by the browser's own parser.
  function report() {
    var shown = {};
    Array.prototype.forEach.call(document.querySelectorAll('#report-fields [data-field]'), function (n) {
      shown[n.getAttribute('data-field')] = n.textContent;
    });
    var link = byId('report-go');
    var url = new URL(link.href);
    var sent = {};
    var names = [];
    url.searchParams.forEach(function (value, name) { sent[name] = value; names.push(name); });
    var option = byId('report-outline');
    return {
      open: byId('report').open,
      title: textOf(byId('report-title')),
      subject: textOf(byId('report-subject')),
      subject_in_text: byId('report-body').contains(byId('report-subject')),
      shown: shown,
      sent: sent,
      names: names,
      address: url.origin + url.pathname,
      hash: url.hash,
      length: link.href.length,
      href: link.href,
      option_shown: byId('report-option').getClientRects().length > 0,
      option_on: option.checked,
      why_none: byId('report-no-outline').hidden ? null : byId('report-no-outline').textContent,
      copy: byId('report-long').hidden ? null : textOf(document.querySelector('.report-copy-code')),
      left: textOf(byId('report-left')),
      left_items: texts(byId('report-left'), 'li'),
      described: (link.getAttribute('aria-describedby') || '').split(' ').map(function (id) {
        return byId(id) ? byId(id).id : null;
      }),
      warning: textOf(byId('report-warning')).replace(new RegExp('\\s+', 'g'), ' '),
      warning_seen: ['report-warning', 'report-names'].every(function (id) {
        return byId(id).getClientRects().length > 0;
      }),
      names_said: textOf(byId('report-names')).replace(new RegExp('\\s+', 'g'), ' '),
      elements_in_text: document.querySelectorAll('#report-fields [data-field] *').length
    };
  }

  function buttonFor(rowId) {
    return Array.prototype.filter.call(document.querySelectorAll('.problem-report'), function (b) {
      return b.getAttribute('data-arg') === rowId;
    })[0];
  }

  function openRow(rowId) {
    byId('doctor-limits').open = true;
    var btn = buttonFor(rowId);
    if (!btn) { throw new Error('no Report button for ' + rowId); }
    btn.focus();
    btn.click();
    return btn;
  }

  function rowId(group, i) { return state.panel.data[group][i].id; }

  function close() { byId('report-close').click(); }

  d.scenario('problems-list', function () {
    return waitForList().then(list);
  });

  // Every row's report, with the option on and off.
  d.scenario('problems-reports', function () {
    return waitForList().then(function () {
      var rows = state.panel.data.problems.concat(state.panel.data.known_limits);
      return rows.map(function (row) {
        openRow(row.id);
        var on = report();
        byId('report-outline').click();
        var off = report();
        close();
        return { id: row.id, on: on, off: off };
      });
    }).then(function (rows) { return { rows: rows, opened: opened, list: list() }; });
  });

  // The daemon's own answer, and everything the page makes of it: the list
  // and each row's report, shown and in the link.
  d.scenario('problems-live', function () {
    return waitForList().then(function () {
      var data = JSON.parse(state.served).data;
      return {
        served: state.served,
        drawn: section().outerHTML,
        reports: data.problems.concat(data.known_limits).map(function (row) {
          openRow(row.id);
          var made = { kind: row.kind, dialog: byId('report').outerHTML, report: report() };
          close();
          return made;
        })
      };
    });
  });

  // The report opened on one row, then two refreshes that change that row
  // and one that drops it.
  d.scenario('problems-frozen', function () {
    var out = {};
    return waitForList().then(function () {
      openRow(rowId('problems', 0));
      out.before = report();
      var next = JSON.parse(JSON.stringify(state.panel));
      next.data.problems[0].count += 41;
      next.data.problems[0].outline.text = 'request outline v1\nformat: chat';
      state.panel = next;
      return d.waitUntil('the changed count', function () {
        return rowsOf('doctor-problems')[0].Count === String(next.data.problems[0].count);
      });
    }).then(function () {
      out.after_change = report();
      byId('report-outline').click();
      byId('report-outline').click();
      out.after_option = report();
      var gone = JSON.parse(JSON.stringify(state.panel));
      gone.data.problems.shift();
      out.rows_before = rowsOf('doctor-problems').length;
      state.panel = gone;
      return d.waitUntil('the dropped row', function () {
        return rowsOf('doctor-problems').length === out.rows_before - 1;
      });
    }).then(function () {
      out.after_drop = report();
      byId('report-go').click();
      out.opened = opened.slice();
      close();
      out.focus_after = document.activeElement.id;
      return out;
    });
  });

  // Where focus is when the report opens and closes, by its button and by
  // the close request Escape makes.
  d.scenario('problems-focus', function () {
    var out = {};
    var btn;
    return waitForList().then(function () {
      out.opened_before = opened.length;
      btn = openRow(rowId('problems', 0));
      out.inside = byId('report').contains(document.activeElement);
      out.focus = document.activeElement.id;
      out.modal = byId('report').matches(':modal');
      out.name = d.accessibleName(byId('report-title'));
      out.labelled_by = byId('report').getAttribute('aria-labelledby');
      out.focusables = Array.prototype.filter.call(
        byId('report').querySelectorAll('a[href], button, input, [tabindex="0"]'),
        function (n) { return n.getClientRects().length > 0; }).map(function (n) { return n.id; });
      return d.waitFor('/status/problems', 2);
    }).then(function () {
      out.still_inside = byId('report').contains(document.activeElement);
      close();
      out.closed = !byId('report').open;
      out.back = document.activeElement === byId(btn.id) && document.activeElement.id !== '';
      openRow(rowId('problems', 0));
      byId('report').requestClose();
      out.escape_closed = !byId('report').open;
      return d.sleep(50);
    }).then(function () {
      out.escape_back = document.activeElement === byId(btn.id);
      out.closedby = byId('report').getAttribute('closedby');
      out.opened = opened.length;
      return out;
    });
  });

  // The Copy button with the clipboard working, refused, and absent with the
  // older copy command refused too.
  d.scenario('problems-copy', function () {
    var out = { written: [] };
    var refuse = false;
    function clipboard(value) { Object.defineProperty(navigator, 'clipboard', { value: value, configurable: true }); }
    var fake = { writeText: function (text) {
      if (refuse) { return Promise.reject(new Error('refused')); }
      out.written.push(text);
      return Promise.resolve();
    } };
    var commands = [];
    var works = true;
    document.execCommand = function (name) {
      commands.push({ name: name, selection: window.getSelection().toString() });
      return works;
    };
    function press() {
      window.getSelection().removeAllRanges();
      byId('report-copied').textContent = '';
      byId('report-copy').click();
      return d.sleep(50).then(function () {
        return { said: byId('report-copied').textContent, commands: commands.splice(0),
          selection: window.getSelection().toString() };
      });
    }
    return waitForList().then(function () {
      openRow(rowId('problems', 0));
      out.report = report();
      clipboard(fake);
      return press();
    }).then(function (r) { out.allowed = r; refuse = true; return press(); })
      .then(function (r) { out.refused = r; clipboard(undefined); works = false; return press(); })
      .then(function (r) {
        out.absent = r;
        out.select_all = d.pressSelectAll(document.querySelector('.report-copy-code'));
        return out;
      });
  });

  // A copy that settles only after the window was closed, after it was opened
  // for another row, or after the option made the text anew; and one that
  // settles while its text still stands. Each is fulfilled and refused.
  d.scenario('problems-late-copy', function () {
    var settle = null;
    var commands = 0;
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: {
      writeText: function () {
        return new Promise(function (resolve, reject) { settle = { fulfilled: resolve, refused: reject }; });
      }
    } });
    document.execCommand = function () { commands += 1; return true; };
    var between = {
      kept: function () {},
      closed: close,
      other_row: function () { close(); openRow(rowId('problems', 2)); },
      same_row: function () { close(); openRow(rowId('problems', 0)); },
      option: function () { byId('report-outline').click(); byId('report-outline').click(); }
    };
    var cases = [];
    Object.keys(between).forEach(function (name) {
      ['fulfilled', 'refused'].forEach(function (how) { cases.push({ name: name, how: how }); });
    });
    function run(c) {
      window.getSelection().removeAllRanges();
      commands = 0;
      openRow(rowId('problems', 0));
      byId('report-copy').click();
      between[c.name]();
      settle[c.how](c.how === 'refused' ? new Error('refused') : undefined);
      return d.sleep(30).then(function () {
        var out = { name: c.name, how: c.how, said: byId('report-copied').textContent, commands: commands,
          selected: window.getSelection().toString().length > 0, long: !byId('report-long').hidden };
        if (byId('report').open) { close(); }
        return out;
      });
    }
    return waitForList().then(function () {
      return cases.reduce(function (before, c) {
        return before.then(function (done) {
          return run(c).then(function (out) { return done.concat([out]); });
        });
      }, Promise.resolve([]));
    }).then(function (all) { return { cases: all }; });
  });

  function pointer() { return document.querySelector('#body-doctor .docproblems'); }

  // What the rest of the page counts and says: none of it may follow the
  // list of routectl's own errors.
  function elsewhere() {
    return { doctor_badge: textOf(byId('badge-doctor')), now_badge: textOf(byId('badge-now')),
      attention: textOf(document.querySelector('#body-doctor [data-source="attention"] .card-head, ' +
        '#body-doctor [data-source="attention"] [data-unit="attention-head"]')),
      verdict: textOf(byId('verdict-state')) + textOf(byId('verdict-text')) };
  }

  // Now as it is drawn on opening it while the list is as it is; then Doctor
  // again.
  function readNow() {
    byId('tab-now').click();
    var now = document.querySelector('#body-now [data-source="attention"]');
    var out = { subjects: texts(now, '.attn-subject'), count: textOf(now.querySelector('[data-unit="attention-head"]')) };
    byId('tab-doctor').click();
    return out;
  }

  // The line at the top of Doctor over a list with rows, one with a single
  // row, one with known limits alone, one that stopped answering and one that
  // is unavailable; then where its link leads.
  d.scenario('problems-pointer', function () {
    var full = state.panel;
    var out = {};
    function read() {
      var line = pointer();
      return { line: textOf(line), elsewhere: elsewhere(),
        stale: !!line && line.closest('[data-source]').classList.contains('section--stale'),
        source: line ? line.closest('[data-source]').getAttribute('data-source') : null };
    }
    function serve(change) {
      state.panel = JSON.parse(JSON.stringify(full));
      change(state.panel);
    }
    function until(label, test) { return d.waitUntil(label, test, 60000).then(read); }
    return waitForList().then(function () {
      out.now_full = readNow();
      out.full = read();
      out.after_models = !!(pointer().closest('[data-source]').previousElementSibling ||
        document.body).querySelector('.docmodels');
      window.scrollTo(0, 0);
      var link = pointer().querySelector('a');
      out.hash_before = location.hash;
      out.history_before = history.length;
      link.focus();
      out.link_focused = document.activeElement === link;
      link.click();
      var heading = document.activeElement;
      out.landed = { id: heading.id, text: heading.textContent, hash: location.hash,
        history: history.length, top: box(heading).top, bar: box(byId('topbar')).bottom };
      return d.waitFor('/status/problems', 2);
    }).then(function () {
      out.kept_focus = document.activeElement.id;
      serve(function (panel) { panel.data.problems.splice(1); });
      return until('one row', function () { return rowsOf('doctor-problems').length === 1; });
    }).then(function (r) {
      out.one = r;
      serve(function (panel) { panel.data.problems = []; });
      return until('known limits alone', function () { return rowsOf('doctor-problems') === null; });
    }).then(function (r) {
      out.limits_only = r;
      out.now_limits_only = readNow();
      state.panel = full;
      return until('the rows again', function () { return rowsOf('doctor-problems'); });
    }).then(function () {
      state.status = 503;
      return until('a kept list', function () { return section().classList.contains('section--stale'); });
    }).then(function (r) {
      out.stale = r;
      state.status = 200;
      state.panel = { schema_version: 1, unavailable: 'db_unavailable', as_of: null, data: null };
      return until('unavailable', function () { return section().querySelector('.unavailable-msg'); });
    }).then(function (r) {
      out.unavailable = r;
      serve(function (panel) { panel.data.known_limits = 'x'; });
      return until('a malformed list', function () { return /invalid_payload/.test(section().textContent); });
    }).then(function (r) { out.malformed = r; return out; });
  });

  // The section and its siblings while the list's own read fails, answers
  // another version, or says it is unavailable, and once it answers again.
  d.scenario('problems-states', function () {
    var good = state.panel;
    var out = {};
    function read() {
      var s = section();
      var said = s.querySelector('.problems-stale');
      return { text: s.textContent, stale: s.classList.contains('section--stale'),
        notice: said ? { opacity: shownOpacity(said), contrast: contrast(getComputedStyle(said).color,
          getComputedStyle(said.closest('.card')).backgroundColor) } : null,
        table_opacity: byId('doctor-problems') ? shownOpacity(byId('doctor-problems')) : null,
        sibling_opacity: shownOpacity(document.querySelector('#body-doctor .docreach')),
        rows: rowsOf('doctor-problems') === null ? null : rowsOf('doctor-problems').length,
        report_drawn: !!document.querySelector('#body-doctor [data-source="doctor"] .docreach'),
        poll: byId('poll-label').textContent, verdict: byId('verdict-text').textContent };
    }
    function until(label, test) { return d.waitUntil(label, test, 60000).then(read); }
    d.hold(function (url) { return url.pathname === '/status/problems' && !out.loading ? 3000 : 0; });
    return d.waitUntil('the report beside a waiting list', function () {
      return document.querySelector('#body-doctor .docreach') && section();
    }).then(function () {
      out.loading = read();
      out.loading.skeleton = !!section().querySelector('.skeleton');
      return waitForList();
    }).then(function () {
      out.live = read();
      state.panel = { schema_version: 1, unavailable: 'db_unavailable', as_of: null, data: null };
      return until('unavailable', function () { return section().querySelector('.unavailable-msg'); });
    }).then(function (r) {
      out.unavailable = r;
      state.panel = JSON.parse(JSON.stringify(good));
      state.panel.schema_version = 2;
      return until('another version', function () { return section().querySelector('.incompatible-msg'); });
    }).then(function (r) {
      out.incompatible = r;
      state.status = 503;
      return until('no answer and nothing kept', function () {
        return /transport failure/.test(section().textContent);
      });
    }).then(function (r) {
      out.dead = r;
      state.panel = JSON.parse(JSON.stringify(good));
      state.panel.data.problems = 'x';
      state.status = 200;
      return until('a malformed list', function () {
        return /invalid_payload/.test(section().textContent);
      });
    }).then(function (r) {
      out.malformed = r;
      state.panel = good;
      return until('the list again', function () { return rowsOf('doctor-problems'); });
    }).then(function (r) {
      out.recovered = r;
      state.status = 503;
      return until('a kept list', function () { return section().classList.contains('section--stale'); });
    }).then(function (r) { out.stale = r; return out; });
  });

  // How often the list is read on another view, on Doctor, and after
  // leaving it.
  d.scenario('problems-only-on-doctor', function () {
    var asked = 0;
    d.hold(function (url) { if (url.pathname === '/status/problems') { asked += 1; } return 0; });
    var out = {};
    return d.waitFor('/status', 3).then(function () {
      out.on_now = asked;
      byId('tab-doctor').click();
      return waitForList();
    }).then(function () {
      out.on_open = asked;
      return d.waitFor('/status/problems', 2);
    }).then(function () {
      out.after_rounds = asked;
      byId('tab-now').click();
      return d.waitFor('/status', 3);
    }).then(function () { out.after_leaving = asked; return out; });
  });

  function box(n) {
    var r = n.getBoundingClientRect();
    return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height };
  }

  // The focus outline a node shows, beside the page's accent.
  function outline(n) {
    var s = getComputedStyle(n);
    var probe = document.createElement('i');
    probe.style.color = 'var(--accent)';
    document.body.appendChild(probe);
    var accent = getComputedStyle(probe).color;
    probe.remove();
    return { focused: document.activeElement === n, width: s.outlineWidth, style: s.outlineStyle,
      is_accent: s.outlineColor === accent, offset: parseFloat(s.outlineOffset) };
  }

  // Boxes of the list, then of the open report, then of one whose outline is
  // too long for the link, at the test's window.
  d.scenario('problems-layout', function () {
    var out = {};
    return waitForList().then(function () {
      byId('doctor-limits').open = true;
      out.inner = { width: window.innerWidth, height: window.innerHeight };
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.dark = matchMedia('(prefers-color-scheme: dark)').matches;
      out.page_scrolls_sideways =
        document.documentElement.scrollWidth > document.documentElement.clientWidth;
      out.buttons = Array.prototype.map.call(document.querySelectorAll('.problem-report'), box);
      out.words = Array.prototype.map.call(document.querySelectorAll('.problem-words'), box);
      var wraps = document.querySelectorAll('.problems-body .tablewrap');
      out.tables = Array.prototype.map.call(wraps, function (w) {
        return { scrolls: w.scrollWidth > w.clientWidth,
          edge: getComputedStyle(w.querySelector('tbody td:last-child')).boxShadow };
      });
      wraps[1].focus();
      out.table_focus = outline(wraps[1]);
      pointer().querySelector('a').click();
      out.heading = { top: box(byId('doctor-problems-title')).top,
        bottom: box(byId('doctor-problems-title')).bottom, bar: box(byId('topbar')).bottom };
      openRow(rowId('problems', 0));
      var dialog = byId('report');
      var body = byId('report-body');
      out.dialog = box(dialog);
      out.body = box(body);
      out.body_scrolls = body.scrollHeight > body.clientHeight;
      out.body_overflow = getComputedStyle(body).overflowY;
      out.sideways = [dialog, body].some(function (n) { return n.scrollWidth > n.clientWidth; });
      out.go = box(byId('report-go'));
      out.close = box(byId('report-close'));
      out.warning = box(byId('report-warning'));
      out.names = box(byId('report-names'));
      out.title_focus = outline(byId('report-title'));
      out.subject = box(byId('report-subject'));
      close();
      openRow(rowId('problems', 2));
      out.long = { open: !byId('report-long').hidden, scrolled: body.scrollTop, body: box(body),
        option: box(byId('report-option')), notice: box(byId('report-long').querySelector('p')),
        copy: box(byId('report-copy')), fields: box(byId('report-fields')), go: box(byId('report-go')),
        sideways: body.scrollWidth > body.clientWidth };
      out.text_font_px = parseFloat(getComputedStyle(document.querySelector('.report-text')).fontSize);
      return out;
    });
  });
})(window.routectlDriver);
