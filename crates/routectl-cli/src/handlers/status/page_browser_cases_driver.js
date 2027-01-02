// ---- scenarios: the review cases on Now and Accounts ------------------------
//
// Test-only snippet for page_browser_cases_tests.rs, injected after
// page_browser_driver.js. The harness serves one review case as its
// builders make it; nothing here rewrites a payload. Each scenario waits for
// the view to draw the case and reads back what a reviewer would see. The
// outage scenario wraps the driver's fetch so chosen aggregate answers fail
// the way an unreachable daemon's do.
(function (d) {
  'use strict';

  // A color as the page resolves `value` (a token reference) for `prop`.
  function resolved(prop, value) {
    var probe = document.createElement('span');
    probe.style[prop] = value;
    document.body.appendChild(probe);
    var out = getComputedStyle(probe)[prop];
    document.body.removeChild(probe);
    return out;
  }

  function stateColors() {
    return {
      ok: resolved('color', 'var(--ok)'),
      warn: resolved('color', 'var(--warn)'),
      neg: resolved('color', 'var(--neg)')
    };
  }

  function texts(root, selector) {
    return Array.prototype.map.call(root.querySelectorAll(selector), function (n) {
      return n.textContent;
    });
  }

  function textIn(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  // ---- Now ------------------------------------------------------------------

  function attentionRows() {
    return Array.prototype.map.call(document.querySelectorAll('#body-now .attn-item'), function (row) {
      return {
        id: row.id,
        subject: textIn(row, '.attn-subject'),
        cause: textIn(row, '.attn-cause'),
        fix: textIn(row, '.attn-fix-code'),
        raw: row.querySelector('.attn-cause') ? row.querySelector('.attn-cause').title || null : null
      };
    });
  }

  function nowSeen() {
    var body = document.getElementById('body-now');
    return {
      empty_title: textIn(body, '.empty-title'),
      base_url: textIn(body, '.empty-baseurl code'),
      glance_none: textIn(body, '.glance-none'),
      glance_pools: Array.prototype.map.call(body.querySelectorAll('.glance-pool'), function (pool) {
        return {
          name: textIn(pool, '.glance-pool-name'),
          seats: texts(pool, '.glance-seat-name')
        };
      }),
      login_dots: Array.prototype.map.call(body.querySelectorAll('.glance-seat'), function (seat) {
        return {
          seat: textIn(seat, '.glance-seat-name'),
          color: getComputedStyle(seat.querySelector('.glance-login-dot')).backgroundColor
        };
      }),
      colors: stateColors(),
      attention: attentionRows(),
      attention_clear: textIn(body, '.attn-clear')
    };
  }

  // The Now view with every section it reads drawn: the attention list and
  // the accounts glance, and the traffic section past its loading state.
  d.scenario('case-now', function () {
    var empty = window.routectlCaseEmpty === true;
    return d.waitUntil('the case on Now', function () {
      var body = document.getElementById('body-now');
      var drawn = body.querySelector('.attn') && body.querySelector('.glance');
      var traffic = empty ? body.querySelector('.empty-baseurl') : body.querySelector('.provcard');
      return drawn && traffic;
    }, 30000).then(nowSeen);
  });

  // Where every meter in each Now pool card ends, once the glance is drawn.
  d.scenario('case-now-bar-edges', function () {
    return d.waitUntil('the glance meters', function () {
      return !!document.querySelector('#body-now .glance-pool .meter-bar');
    }, 30000).then(function () { return d.barEdges('#body-now .glance-pool'); });
  });

  // ---- Accounts -------------------------------------------------------------

  function accountRows() {
    return Array.prototype.map.call(document.querySelectorAll('#body-accounts .acct-seat'), function (row) {
      var traffic = row.querySelectorAll('td.acct-traffic, td.acct-cost');
      return {
        id: row.id,
        name: textIn(row, '.acct-name'),
        login: textIn(row, '.acct-login'),
        login_color: getComputedStyle(row.querySelector('.acct-login')).color,
        dot_color: getComputedStyle(row.querySelector('.acct-state-dot')).backgroundColor,
        cause: textIn(row, '.acct-cause'),
        fix: textIn(row, '.acct-fix-code'),
        nowin: textIn(row, '.acct-nowin'),
        windows: row.querySelectorAll('.meter').length,
        stale_windows: row.querySelectorAll('.meter--stale').length,
        resets: texts(row, '.meter-reset'),
        traffic: Array.prototype.map.call(traffic, function (c) { return c.textContent; }).join(' '),
        requests: textIn(row, '.acct-traffic-req'),
        places: row.querySelectorAll('.acct-place').length,
        place_entries: texts(row, '.acct-place-entry')
      };
    });
  }

  function accountsSeen() {
    var body = document.getElementById('body-accounts');
    return {
      pools: texts(body, '.acct-pool > .card-head .card-title'),
      pool_hints: texts(body, '.acct-pool > .card-head .card-hint'),
      pools_hint: textIn(body, '[data-unit="accounts-pools"] > .card-head .card-hint'),
      rows: accountRows(),
      colors: stateColors(),
      error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length
    };
  }

  // Accounts with its rows drawn and the seat QUERY answered, so every
  // traffic line reads the answer rather than its loading note.
  d.scenario('case-accounts', function () {
    return d.waitUntil('the case on Accounts', function () {
      var rows = document.querySelectorAll('#body-accounts .acct-seat');
      if (!rows.length) { return false; }
      return Array.prototype.every.call(rows, function (row) {
        var note = row.querySelector('.acct-traffic-note');
        return !note || note.textContent !== 'Loading';
      });
    }, 30000).then(accountsSeen);
  });

  // Each window column of every pool table: the left and right edge of
  // every bar in it and the figure beside each, with how the page fit.
  function columnEdges(table) {
    var heads = table.querySelectorAll('thead th');
    var cols = [];
    Array.prototype.forEach.call(table.querySelectorAll('tr.acct-seat-row'), function (tr) {
      Array.prototype.forEach.call(tr.children, function (cell, i) {
        var bar = cell.querySelector('.meter-bar');
        if (!bar) { return; }
        var box = bar.getBoundingClientRect();
        var figure = cell.querySelector('.meter-pct');
        var pct = figure.getBoundingClientRect();
        (cols[i] = cols[i] || { head: heads[i].textContent, bars: [] }).bars.push({
          pct: figure.textContent,
          left: box.left, right: box.right, pct_left: pct.left, pct_right: pct.right
        });
      });
    });
    return cols.filter(Boolean);
  }

  function wrapScrolls(table) {
    var wrap = table.closest('.tablewrap');
    return wrap.scrollWidth > wrap.clientWidth + 1;
  }

  d.scenario('case-accounts-columns', function () {
    return d.waitUntil('the pool tables', function () {
      return !!document.querySelector('#body-accounts .acct-table .meter-bar');
    }, 30000).then(function () {
      var tables = document.querySelectorAll('#body-accounts .acct-pool .acct-table');
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        dark: matchMedia('(prefers-color-scheme: dark)').matches,
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        seat_cards: document.querySelectorAll('#body-accounts .acct-seat.card, #body-accounts .acct-seat .card').length,
        tables: Array.prototype.map.call(tables, function (t) {
          return {
            id: t.id,
            card: !!t.closest('.card.acct-pool'),
            scrolls: wrapScrolls(t),
            columns: columnEdges(t)
          };
        })
      };
    });
  });

  // How far apart two characters' tops may sit and still be on one line.
  var LINE_SLACK_PX = 1;

  // The text of each line `node` draws, top to bottom: every character is
  // measured on its own and grouped by the top of its line box.
  function drawnLines(node) {
    var lines = [];
    var walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    for (var text = walker.nextNode(); text; text = walker.nextNode()) {
      for (var i = 0; i < text.length; i++) {
        var range = document.createRange();
        range.setStart(text, i);
        range.setEnd(text, i + 1);
        var box = range.getClientRects()[0];
        if (!box || box.width === 0) { continue; }
        var last = lines[lines.length - 1];
        if (last && Math.abs(last.top - box.top) <= LINE_SLACK_PX) {
          last.text += text.data.charAt(i);
        } else {
          lines.push({ top: box.top, text: text.data.charAt(i) });
        }
      }
    }
    return lines.map(function (line) { return line.text; });
  }

  // The column template every Accounts table shares: each table's window
  // heads and their left edges, every bar's left edge and width by its
  // column's head, and how tall each account name draws and the text of
  // each of its lines, so a name that wraps shows against one that does
  // not.
  function templateOf(table) {
    var heads = Array.prototype.slice.call(table.querySelectorAll('thead th'));
    var bars = [];
    Array.prototype.forEach.call(table.querySelectorAll('tr.acct-seat-row'), function (tr) {
      Array.prototype.forEach.call(tr.children, function (cell, i) {
        var bar = cell.querySelector('.meter-bar');
        if (!bar) { return; }
        var box = bar.getBoundingClientRect();
        bars.push({ head: heads[i].textContent, left: box.left, width: box.width });
      });
    });
    return {
      id: table.id,
      scrolls: wrapScrolls(table),
      heads: heads.map(function (th) {
        return { text: th.textContent, left: th.getBoundingClientRect().left };
      }),
      bars: bars,
      names: Array.prototype.map.call(table.querySelectorAll('.acct-name'), function (n) {
        return { text: n.textContent, height: n.getBoundingClientRect().height,
          lines: drawnLines(n), right: drawnRight(n),
          cell_right: contentRight(n.closest('th')) };
      })
    };
  }

  // The right edge of what `node` draws: its text and boxes, including any
  // that run past the node's own box.
  function drawnRight(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    return range.getBoundingClientRect().right;
  }

  // The right edge of `cell`'s content box.
  function contentRight(cell) {
    var style = getComputedStyle(cell);
    return cell.getBoundingClientRect().right - parseFloat(style.paddingRight) -
      parseFloat(style.borderRightWidth);
  }

  d.scenario('case-accounts-template', function () {
    return d.waitUntil('the pool tables', function () {
      return !!document.querySelector('#body-accounts .acct-table .meter-bar');
    }, 30000).then(function () {
      document.getElementById('pane-accounts').getAnimations().forEach(function (a) { a.finish(); });
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        tables: Array.prototype.map.call(
          document.querySelectorAll('#body-accounts .acct-pool .acct-table'), templateOf)
      };
    });
  });

  // Every window cell of the pool table: the column's head, then for each
  // account what the cell holds, a meter or the dash with its spoken name.
  d.scenario('case-accounts-window-cells', function () {
    return d.waitUntil('the pool table', function () {
      return !!document.querySelector('#body-accounts .acct-table .meter-bar');
    }, 30000).then(function () {
      var table = document.querySelector('#body-accounts .acct-pool .acct-table');
      var heads = Array.prototype.map.call(table.querySelectorAll('thead th'), function (th) {
        return d.shownText(th);
      });
      return {
        heads: heads,
        seats: Array.prototype.map.call(table.querySelectorAll('.acct-seat'), function (seat) {
          return {
            name: textIn(seat, '.acct-name'),
            cells: Array.prototype.map.call(seat.querySelectorAll('td.acct-win'), function (td) {
              var none = td.querySelector('.acct-win-none');
              return {
                meter: !!td.querySelector('.meter .meter-bar'),
                pct: textIn(td, '.meter-pct'),
                shown: none ? d.shownText(none) : null,
                spoken: none ? d.accessibleName(none) : null,
                meter_name: td.querySelector('.meter') ? d.accessibleName(td.querySelector('.meter')) : null
              };
            })
          };
        })
      };
    });
  });

  // ---- every view in turn -------------------------------------------------------

  var TABS = ['now', 'accounts', 'traffic', 'models', 'config', 'doctor'];

  // A view drawn past its loading state: its pane shown and not pending, no
  // skeleton left in its body, and something drawn there.
  function viewDrawn(tab) {
    var pane = document.getElementById('pane-' + tab);
    var body = document.getElementById('body-' + tab);
    return !pane.hidden && !pane.hasAttribute('aria-busy') &&
      !body.querySelector('.skeleton') && body.children.length > 0;
  }

  function viewSeen(tab) {
    var body = document.getElementById('body-' + tab);
    return {
      tab: tab,
      error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length,
      text_chars: body.textContent.length
    };
  }

  // Each view opened by its tab, in tab order, read once it has drawn.
  d.scenario('case-every-view', function () {
    var seen = [];
    var step = Promise.resolve();
    TABS.forEach(function (tab) {
      step = step.then(function () {
        document.getElementById('tab-' + tab).click();
        return d.waitUntil('the ' + tab + ' view', function () { return viewDrawn(tab); }, 30000);
      }).then(function () { seen.push(viewSeen(tab)); });
    });
    return step.then(function () { return { views: seen }; });
  });

  // ---- config names: one face on every view -----------------------------------

  // Where each view draws a config name the operator typed, by kind, and
  // where it draws a figure or words beside one: each selector's text and
  // the face of the innermost element holding it.
  var NAME_PLACES = {
    now: [
      ['pool', '.glance-pool-name'],
      ['seat', '.glance-seat-name'],
      ['attention seat', '[id^="now-attention-kaccount_5f_"] .attn-subject'],
      ['provider', '.provcard:not(.provcard--all):not(.provcard--more) .provcard-name'],
      ['words', '.provcard--all .provcard-name']
    ],
    accounts: [
      ['pool', '.acct-pool:not(#accounts-nopool) > .card-head .card-title'],
      ['words', '#accounts-nopool > .card-head .card-title'],
      ['seat', '.acct-name'],
      ['figure', '.acct-traffic-req']
    ],
    traffic: [
      ['model', '#traffic-groups tbody th[scope="row"]'],
      ['figure', '#traffic-groups tbody td.num']
    ],
    models: [
      ['upstream', '#models-lanes .models-upstream'],
      ['provider', '#models-lanes-detail .models-lane-head'],
      ['nickname', '#models-lanes-detail .models-link'],
      ['words', '#models-lanes-detail .models-row:not(.models-path) > .models-row-name']
    ],
    config: [
      ['nickname', '#config-models tbody th[scope="row"]'],
      ['provider', '#config-models tbody td:nth-child(3)'],
      ['upstream', '#config-models tbody td:nth-child(4)'],
      ['pool', '#config-pools tbody th[scope="row"]'],
      ['seat', '#config-pools .cfgpool-entry'],
      ['words', '#config-pools tbody td:nth-child(2)']
    ],
    doctor: [
      ['seat', '#doctor-passes-kauth .docpass-name'],
      ['nickname', '#doctor-passes-kknobs .docpass-name'],
      ['words', '#doctor-findings-kconfig .docfinding-name'],
      ['figure', '.docreach-value']
    ]
  };

  // The face a reader sees `node`'s text in: the deepest descendant that
  // holds all of its text. A node of words around one name ("Pool seats")
  // is read at the name, `name` its text.
  function faceOf(node) {
    var at = node;
    while (at.children.length === 1 && at.children[0].textContent === at.textContent) {
      at = at.children[0];
    }
    var mono = function (n) { return /monospace/.test(getComputedStyle(n).fontFamily); };
    var named = Array.prototype.filter.call(at.children, mono);
    if (named.length === 1) {
      return { text: node.textContent.trim(), name: named[0].textContent, face: 'mono',
        words_face: mono(at) ? 'mono' : 'sans' };
    }
    return { text: node.textContent.trim(), face: mono(at) ? 'mono' : 'sans' };
  }

  function namesOn(view) {
    var body = document.getElementById('body-' + view);
    return NAME_PLACES[view].map(function (place) {
      var nodes = Array.prototype.filter.call(body.querySelectorAll(place[1]), function (n) {
        return n.getClientRects().length > 0 && n.textContent.trim() !== '';
      });
      return {
        view: view,
        kind: place[0],
        selector: place[1],
        drawn: nodes.length,
        faces: nodes.map(faceOf),
        size: nodes.length ? getComputedStyle(nodes[0]).fontSize : null
      };
    });
  }

  function openView(view, ready) {
    document.getElementById('tab-' + view).click();
    return d.waitUntil('the ' + view + ' names', function () {
      var b = document.getElementById('body-' + view);
      return !!b && !b.querySelector('.skeleton') && !!b.querySelector(ready);
    }, 30000);
  }

  d.scenario('case-name-faces', function () {
    var out = [];
    var steps = [
      ['now', '.glance-seat-name'],
      ['accounts', '.acct-traffic-req'],
      ['traffic', '#traffic-groups tbody tr.exp-row'],
      ['models', '#models-lanes-detail .models-link'],
      ['config', '#config-pools tbody tr'],
      ['doctor', '#doctor-passes .docpass-kind']
    ];
    var step = Promise.resolve();
    steps.forEach(function (s) {
      step = step.then(function () { return openView(s[0], s[1]); }).then(function () {
        if (s[0] === 'doctor') {
          document.getElementById('doctor-passes').open = true;
          Array.prototype.forEach.call(document.querySelectorAll('#doctor-passes .docpass-kind'),
            function (kind) { kind.open = true; });
        }
        out = out.concat(namesOn(s[0]));
      });
    });
    return step.then(function () { return { places: out }; });
  });

  // Every account name the Now, Accounts, Config and Traffic (by seat) views
  // draw, each Traffic one after its key, and the subject of each
  // needs-attention item on Now and Doctor.
  d.scenario('case-account-names', function () {
    var out = {};
    return openView('now', '.attn-subject').then(function () {
      out.now = texts(document, '#body-now .glance-seat-name');
      out.now_items = texts(document, '#body-now .attn-subject');
      return openView('accounts', '.acct-name');
    }).then(function () {
      out.accounts = texts(document, '#body-accounts .acct-name');
      return openView('config', '.cfgpool-entry');
    }).then(function () {
      out.config = texts(document, '#body-config .cfgpool-entry');
      out.config_no_label = document.querySelectorAll('#body-config .cfgpool-login').length;
      return openView('doctor', '.attn-subject');
    }).then(function () {
      out.doctor_items = texts(document, '#body-doctor .attn-subject');
      return openView('traffic', '#traffic-groups');
    }).then(function () {
      document.getElementById('usage-groupby-kseat').click();
      return d.waitUntil('the traffic by seat', function () {
        return !!document.getElementById('traffic-groups-kanthropic_23_a');
      }, 30000);
    }).then(function () {
      out.traffic = {};
      Array.prototype.forEach.call(
        document.querySelectorAll('#traffic-groups tr.exp-row'), function (tr) {
          out.traffic[tr.id] = tr.querySelector('th').textContent;
        });
      return out;
    });
  });

  // ---- table rows: one pitch, figures in one right-aligned column -----------

  function flatText(el) {
    return el.textContent.replace(/\s+/g, ' ').trim();
  }

  // How many text lines the tallest cell of `row` holds: its contents' drawn
  // height over the line height, so a pill or a toggle button on one line
  // still counts as one.
  function rowLines(row) {
    return Array.prototype.reduce.call(row.cells, function (most, cell) {
      var range = document.createRange();
      range.selectNodeContents(cell);
      var line = parseFloat(getComputedStyle(cell).lineHeight);
      return Math.max(most, Math.round(range.getBoundingClientRect().height / line) || 1);
    }, 1);
  }

  // A figure cell as the eye meets it: its alignment and its own face and
  // figures, and whether any element inside it is set in monospace.
  function figureCell(cell) {
    var style = getComputedStyle(cell);
    var inner = Array.prototype.some.call(cell.querySelectorAll('*'), function (n) {
      return /monospace/.test(getComputedStyle(n).fontFamily);
    });
    return {
      text: flatText(cell),
      text_align: style.textAlign,
      font_family: style.fontFamily,
      numeric: style.fontVariantNumeric,
      mono_inside: inner
    };
  }

  // Every drawn body row of the drawn tables in `view`, with its height and
  // line count, every figure cell with its table, each row head with its
  // table and face, and each table's figure column heads. An opened row's detail is not a body row of the table; it
  // is left out.
  function tableRows(view) {
    var body = document.getElementById('body-' + view);
    var rows = [];
    var figures = [];
    var numericHeads = {};
    var rowHeads = [];
    Array.prototype.forEach.call(body.querySelectorAll('table'), function (t) {
      numericHeads[t.id] = Array.prototype.map.call(
        t.querySelectorAll('thead th.num'), flatText);
      Array.prototype.forEach.call(t.tBodies, function (tb) {
        Array.prototype.forEach.call(tb.rows, function (row) {
          if (row.classList.contains('detail-row') || !row.getClientRects().length > 0) { return; }
          rows.push({
            table: t.id,
            row: row.id || flatText(row).slice(0, 40),
            height: row.getBoundingClientRect().height,
            lines: rowLines(row)
          });
          var head = row.querySelector('th[scope="row"]');
          if (head) {
            rowHeads.push({ table: t.id, text: flatText(head), font_family: getComputedStyle(head).fontFamily });
          }
          Array.prototype.forEach.call(row.querySelectorAll('td.num'), function (cell) {
            var fig = figureCell(cell);
            fig.table = t.id;
            figures.push(fig);
          });
        });
      });
    });
    return { rows: rows, figures: figures, numeric_heads: numericHeads, row_heads: rowHeads };
  }

  function tableView(view, ready) {
    document.getElementById('tab-' + view).click();
    return d.waitUntil('the ' + view + ' tables', function () {
      var b = document.getElementById('body-' + view);
      return !!b && !b.querySelector('.skeleton') && !!b.querySelector(ready);
    }, 30000).then(function () { return tableRows(view); });
  }

  d.scenario('case-table-rows', function () {
    var out = {
      inner_width: window.innerWidth,
      root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
      dark: matchMedia('(prefers-color-scheme: dark)').matches
    };
    return tableView('traffic', '#traffic-groups tbody tr.exp-row').then(function (traffic) {
      out.traffic = traffic;
      return tableView('config', '#config-models tbody tr.exp-row');
    }).then(function (config) {
      out.config = config;
      return out;
    });
  });

  // ---- table heads: one muted color, number heads included -------------------

  function tokenColor(prop) {
    var probe = document.createElement('span');
    probe.style.color = 'var(' + prop + ')';
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }

  // Every drawn column head of `view`'s tables with its color, and every
  // body figure cell's color.
  function headColors(view) {
    var body = document.getElementById('body-' + view);
    var heads = Array.prototype.filter.call(body.querySelectorAll('thead th'), function (th) {
      return th.getClientRects().length > 0;
    }).map(function (th) {
      return { view: view, text: flatText(th), num: th.classList.contains('num'), color: getComputedStyle(th).color };
    });
    var figures = Array.prototype.map.call(body.querySelectorAll('tbody td.num'), function (td) {
      return getComputedStyle(td).color;
    });
    return { heads: heads, figure_colors: figures };
  }

  function headView(view, ready) {
    document.getElementById('tab-' + view).click();
    return d.waitUntil('the ' + view + ' tables', function () {
      var b = document.getElementById('body-' + view);
      return !!b && !b.querySelector('.skeleton') && !!b.querySelector(ready);
    }, 30000).then(function () { return headColors(view); });
  }

  d.scenario('case-table-heads', function () {
    var out = { faint: tokenColor('--faint'), fg: tokenColor('--fg'), views: [] };
    return headView('accounts', '.acct-table tbody tr').then(function (v) {
      out.views.push(v);
      return headView('traffic', '#traffic-groups tbody tr.exp-row');
    }).then(function (v) {
      out.views.push(v);
      return headView('config', '#config-models tbody tr.exp-row');
    }).then(function (v) {
      out.views.push(v);
      return out;
    });
  });

  // ---- an outage on the open view --------------------------------------------

  var failing = false;
  var inner = window.fetch;
  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    return inner(input, init).then(function (resp) {
      if (failing && url.pathname === '/status') { throw new TypeError('Failed to fetch'); }
      return resp;
    });
  };

  function strip() {
    var node = document.getElementById('verdict');
    var note = document.getElementById('verdict-note');
    return {
      text: document.getElementById('verdict-text').textContent,
      dimmed: node.classList.contains('verdict--stale'),
      note: note.hidden ? null : note.textContent
    };
  }

  function badges() {
    var out = {};
    Array.prototype.forEach.call(document.querySelectorAll('.tab-badge'), function (node) {
      out[node.id.replace(/^badge-/, '')] = node.hidden ? null : {
        text: node.textContent,
        dimmed: node.classList.contains('tab-badge--dimmed')
      };
    });
    return out;
  }

  // The served verdict and badges, then `window.routectlCaseFailures`
  // aggregate rounds that fail, each observed once the strip marks it, with
  // the open view's section count kept as the proof its content stayed.
  d.scenario('case-outage', function () {
    var view = location.hash.replace(/^#/, '').split('?')[0];
    var body = document.getElementById('body-' + view);
    var out = { failed: [] };
    var step = d.waitUntil('the served verdict', function () {
      var t = strip().text;
      return t && t !== 'Checking routing state' && body.querySelector('.ovsection');
    }, 30000).then(function () {
      return d.waitFor('/status', 1);
    }).then(function () {
      out.live = { strip: strip(), badges: badges(), sections: body.querySelectorAll('.ovsection').length };
      failing = true;
    });
    for (var i = 0; i < window.routectlCaseFailures; i++) {
      step = step.then(function () {
        return d.waitFor('/status', 1);
      }).then(function () {
        return d.waitUntil('the strip to mark the failure', function () { return strip().dimmed; });
      }).then(function () {
        out.failed.push({ strip: strip(), badges: badges(), sections: body.querySelectorAll('.ovsection').length });
      });
    }
    return step.then(function () { return out; });
  });
})(window.routectlDriver);
