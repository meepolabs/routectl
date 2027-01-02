// ---- scenarios: the Traffic table ----------------------------------------
//
// Test-only snippet injected after page_browser_driver.js. A scenario that
// needs a QUERY answer the populated fixtures do not hold reads it from
// `window.routectlTrafficAnswers`, keyed by `group_by`, as the server built
// it (a list is answered in turn, its last entry repeating); every other
// answer is the harness's own. `window.routectlTrafficFail`
// fails the Traffic QUERY: `network` fails every one the way an unreachable
// daemon does, `unavailable-after-first` answers every one after the first
// with the ledger's `db_unavailable`.
(function (d) {
  'use strict';

  var TABLE = 'traffic-groups';
  var SECTION = '#body-traffic [data-source="query"]';

  var served = window.routectlTrafficAnswers || {};
  var failMode = window.routectlTrafficFail || null;
  var trafficAnswers = 0;
  var answersTo = {};
  var inner = window.fetch;
  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    return inner(input, init).then(function (resp) {
      if (url.pathname !== '/status/query' || !init || typeof init.body !== 'string') {
        return resp;
      }
      var body = JSON.parse(init.body);
      if (body.bucket) { return resp; }
      trafficAnswers += 1;
      if (failMode === 'network') { throw new TypeError('Failed to fetch'); }
      answersTo[body.group_by] = (answersTo[body.group_by] || 0) + 1;
      var answer = served[body.group_by];
      if (Array.isArray(answer)) {
        answer = answer[Math.min(answersTo[body.group_by], answer.length) - 1];
      }
      if (failMode === 'unavailable-after-first' && trafficAnswers > 1) {
        return resp.json().then(function (json) {
          return jsonResponse({
            schema_version: json.schema_version, as_of: null, data: null, unavailable: 'db_unavailable'
          });
        });
      }
      return answer ? jsonResponse(answer) : resp;
    });
  };

  function jsonResponse(value) {
    return new Response(JSON.stringify(value), {
      status: 200,
      headers: { 'Content-Type': 'application/json' }
    });
  }

  function byId(id) {
    var node = document.getElementById(id);
    if (!node) { throw new Error('no element #' + id); }
    return node;
  }

  function rows() {
    return Array.prototype.slice.call(document.querySelectorAll('#' + TABLE + ' tr.exp-row'));
  }

  function rowLabel(tr) {
    return tr.querySelector('th').textContent;
  }

  function cellTexts(tr) {
    return Array.prototype.map.call(tr.querySelectorAll('th, td.num'), function (c) {
      return c.textContent;
    });
  }

  function tableShown() {
    return d.waitUntil('the traffic table', function () {
      return rows().length > 0 && !document.querySelector('#body-traffic .skeleton');
    });
  }

  // A closed row's Requests cell: the figure alone, then each line under it.
  function requestsFigure(tr) {
    return tr.querySelector('td.num').firstElementChild;
  }

  function endedLines(tr) {
    return Array.prototype.slice.call(tr.querySelector('td.num').children, 1);
  }

  function textIn(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  function keysIn(node) {
    return Array.prototype.map.call(node.querySelectorAll('.traffic-key'), function (k) {
      return k.textContent;
    });
  }

  // The box of the first node under `root` matching `selector`, or null.
  function boxIn(root, selector) {
    var node = root.querySelector(selector);
    return node ? box(node) : null;
  }

  // One line of a detail block: its label, name, count and share as drawn,
  // its whole text, the keys it shows, its top offset, and the boxes of the
  // line, its label, its value and each part of its value.
  function blockLine(line) {
    var count = line.querySelector('.traffic-count');
    var figures = count ? count.children : [];
    return {
      label: textIn(line, '.traffic-steplabel'),
      name: textIn(line, '.traffic-stepname'),
      hint: textIn(line, '.traffic-stephint'),
      req: count ? parseInt(figures[0].textContent, 10) : null,
      share: figures.length > 1 ? figures[1].textContent : null,
      text: line.textContent,
      keys: keysIn(line),
      rows: tallyRows(line),
      top: line.getBoundingClientRect().top,
      line_box: box(line),
      label_box: boxIn(line, '.traffic-steplabel'),
      value_box: boxIn(line, '.traffic-stepvalue'),
      part_boxes: {
        name: boxIn(line, '.traffic-stepname'),
        hint: boxIn(line, '.traffic-stephint'),
        count: boxIn(line, '.traffic-count')
      }
    };
  }

  // A tally's rows as [name, value] pairs, the value '' when the row has
  // none, with the boxes of each name and value.
  function tallyRows(root) {
    return Array.prototype.map.call(root.querySelectorAll('.traffic-tally-row'), function (row) {
      var name = row.children[0], value = row.children[1];
      var hinted = name.querySelector('.has-hint') || name;
      return {
        name: d.shownText(name), value: value.textContent,
        name_title: hinted.title || null, name_read: name.textContent,
        name_box: box(name), value_box: box(value)
      };
    });
  }

  // A tally block (the error classes): its label, its rows, and the boxes
  // of its label and its body.
  function tallyBlock(detail, selector) {
    var block = detail.querySelector(selector);
    if (!block) { return null; }
    return {
      head: textIn(block, '.dpanel-label'),
      label_box: boxIn(block, '.dpanel-label'),
      body_box: boxIn(block, '.dpanel-body'),
      rows: tallyRows(block)
    };
  }

  function blockLines(detail, selector) {
    var block = detail.querySelector(selector);
    if (!block) { return null; }
    return {
      head: textIn(block, '.dpanel-label'),
      in_grid: !!block.closest('.deflist'),
      lines: Array.prototype.map.call(block.querySelectorAll('.traffic-line'), blockLine)
    };
  }

  function box(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, top: r.top, bottom: r.bottom };
  }

  // One row's opened detail: the dt -> dd pairs in order with their boxes
  // (each key as shown, its tooltip, and its text as a screen reader reads
  // it), then the alias chain and the missing prices, each a block of lines.
  function detailOf(rowId) {
    var detail = byId(rowId + '-detail');
    return {
      pairs: Array.prototype.map.call(detail.querySelectorAll('.def'), function (def) {
        var dt = def.querySelector('dt'), dd = def.querySelector('dd');
        return {
          term: d.shownText(dt), term_title: dt.title || null, term_name: dt.textContent,
          term_spoken: d.accessibleName(dt),
          text: dd.textContent, term_box: box(dt), value_box: box(dd)
        };
      }),
      errors: tallyBlock(detail, '.traffic-errors'),
      ended: tallyBlock(detail, '.traffic-ended'),
      sources: tallyBlock(detail, '.traffic-sources'),
      chain: blockLines(detail, '.traffic-chain'),
      prices: blockLines(detail, '.traffic-prices')
    };
  }

  // The view after each entry of the list `routectlTrafficAnswers` serves for
  // the model grouping, the first row of `routectlTrafficOpen` opened once.
  d.scenario('traffic-sources-across-answers', function () {
    var rowId = TABLE + '-' + window.routectlTrafficOpen[0];
    var out = [];
    function observe() {
      var row = byId(rowId);
      out.push({
        cost: costFigureSeen(row.querySelector('.cost-fig')),
        sources: detailOf(rowId).sources,
        detail_shown: !byId(rowId + '-detail').hidden
      });
    }
    var step = tableShown().then(function () { return openRow(rowId); }).then(observe);
    served.model.slice(1).forEach(function (_, i) {
      step = step.then(function () {
        return d.waitUntil('answer ' + (i + 2), function () { return answersTo.model >= i + 2; });
      }).then(function () { return d.sleep(200); }).then(observe);
    });
    return step.then(function () { return out; });
  });

  function openRow(rowId) {
    byId(rowId + '-toggle').click();
    return d.waitUntil('the opened detail', function () {
      return !byId(rowId + '-detail').hidden;
    });
  }

  // ---- a dense table fits one screen ----------------------------------------

  // How many lines a head's label runs over.
  function headLines(btn) {
    var range = document.createRange();
    range.selectNodeContents(btn);
    var tops = [];
    Array.prototype.forEach.call(range.getClientRects(), function (r) {
      if (tops.indexOf(Math.round(r.top)) < 0) { tops.push(Math.round(r.top)); }
    });
    return tops.length;
  }

  function inView(node, scroller) {
    var r = node.getBoundingClientRect();
    var box = scroller.getBoundingClientRect();
    return r.left >= box.left && r.right <= box.right;
  }

  d.scenario('traffic-dense', function () {
    return tableShown().then(function () {
      var all = rows();
      return {
        inner_width: window.innerWidth,
        inner_height: window.innerHeight,
        headers: Array.prototype.map.call(
          document.querySelectorAll('#' + TABLE + ' thead th'), function (th) {
            return th.textContent;
          }),
        rows: all.length,
        labels: all.map(rowLabel),
        below_fold: all.filter(function (tr) {
          return tr.getBoundingClientRect().bottom > window.innerHeight;
        }).map(rowLabel),
        page_scrolls: document.documentElement.scrollHeight > window.innerHeight,
        page_scrolls_sideways: document.documentElement.scrollWidth > window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        cost_head_lines: headLines(byId(TABLE + '-sort-kcost')),
        cost_head_seen: inView(byId(TABLE + '-sort-kcost'), byId(TABLE + '-wrap')),
        // The scroller's own reach, its side padding included, which is what
        // decides whether it scrolls.
        table_width: byId(TABLE + '-wrap').scrollWidth,
        wrap_width: byId(TABLE + '-wrap').clientWidth
      };
    });
  });

  // ---- a sorted, opened table survives a refresh ----------------------------

  function keptObservation(row, detail, sortBtn) {
    var live = rows();
    return {
      same_row: row === document.getElementById(row.id),
      same_detail: detail === document.getElementById(detail.id),
      detail_shown: !byId(detail.id).hidden,
      expanded: byId(row.id + '-toggle').getAttribute('aria-expanded'),
      same_sort_button: sortBtn === document.getElementById(sortBtn.id),
      aria_sort: sortBtn.parentNode.getAttribute('aria-sort'),
      order: live.map(rowLabel),
      requests: live.map(function (tr) { return parseInt(requestsFigure(tr).textContent, 10); }),
      figure: cellTexts(row).join(' | '),
      hash: location.hash
    };
  }

  d.scenario('traffic-kept', function () {
    return tableShown().then(function () {
      byId(TABLE + '-sort-krequests').click();
      return d.waitUntil('the ascending sort', function () {
        var btn = document.getElementById(TABLE + '-sort-krequests');
        return btn && btn.parentNode.getAttribute('aria-sort') === 'ascending';
      });
    }).then(function () {
      return openRow(TABLE + '-ksonnet');
    }).then(function () {
      var row = byId(TABLE + '-ksonnet');
      var detail = byId(TABLE + '-ksonnet-detail');
      var sortBtn = byId(TABLE + '-sort-krequests');
      return d.acrossRounds('/status/query', 2, function () {
        return keptObservation(row, detail, sortBtn);
      });
    });
  });

  // ---- a range change is pending before it relabels -------------------------

  function sectionState() {
    var section = document.querySelector(SECTION);
    var hint = section && section.querySelector('.card-hint');
    return {
      busy: byId('pane-traffic').getAttribute('aria-busy'),
      section_pending: !!section && section.classList.contains('section--pending'),
      table: !!document.getElementById(TABLE),
      hint: hint ? hint.textContent : null,
      height: section ? section.offsetHeight : 0,
      status: byId('status-traffic').textContent,
      picker_top: Math.round(byId('usage-groupby-kmodel').getBoundingClientRect().top)
    };
  }

  // What a pending scenario picks: the Week range, or with
  // `routectlTrafficPendingGroupBy` set, that grouping.
  function pickPending() {
    var dim = window.routectlTrafficPendingGroupBy;
    if (dim) { byId('usage-groupby-k' + dim).click(); } else { d.pickWindow('week'); }
  }

  // Whether a QUERY body asks for what the clicked control selects.
  function asksForPending(body) {
    var dim = window.routectlTrafficPendingGroupBy;
    return dim ? body.group_by === dim : body.window === 'week';
  }

  d.scenario('traffic-range-pending', function () {
    var out = { samples: [] };
    var settled = false;
    d.hold(function (url, init) {
      var body = init && typeof init.body === 'string' ? JSON.parse(init.body) : null;
      return body && asksForPending(body) ? 3000 : 0;
    });
    return tableShown().then(function () {
      out.before = sectionState();
      // Every repaint from the click up to and including the first one that
      // is no longer busy.
      var observer = new MutationObserver(function () {
        if (settled) { return; }
        var s = sectionState();
        out.samples.push(s);
        if (s.busy === null) { settled = true; }
      });
      observer.observe(byId('pane-traffic'), {
        subtree: true, childList: true, characterData: true, attributes: true
      });
      pickPending();
      out.at_click = sectionState();
      return d.waitUntil('the new table', function () {
        var s = sectionState();
        return s.table && s.busy === null;
      }).then(function () { observer.disconnect(); });
    }).then(function () {
      out.after = sectionState();
      return out;
    });
  });

  // A tall table grouped by model, then the alias grouping answered with no
  // traffic, then the provider grouping with its answer held: the section's
  // height under each, and at the click and on every pending repaint.
  d.scenario('traffic-reserve-after-empty', function () {
    var out = { pending: [] };
    d.hold(function (url, init) {
      var body = init && typeof init.body === 'string' ? JSON.parse(init.body) : null;
      return body && body.group_by === 'provider' ? 3000 : 0;
    });
    function settledWithout() {
      var s = sectionState();
      var section = document.querySelector(SECTION);
      return !s.table && s.busy === null && !!section && !section.querySelector('.skeleton') &&
        !!section.querySelector('.empty');
    }
    return tableShown().then(function () {
      out.table = sectionState();
      byId('usage-groupby-kalias').click();
      return d.waitUntil('the empty alias answer', settledWithout);
    }).then(function () {
      out.empty = sectionState();
      var observer = new MutationObserver(function () {
        var s = sectionState();
        if (s.busy === 'true') { out.pending.push(s); }
      });
      observer.observe(byId('pane-traffic'), {
        subtree: true, childList: true, characterData: true, attributes: true
      });
      byId('usage-groupby-kprovider').click();
      out.at_click = sectionState();
      return d.waitUntil('the provider answer', function () {
        return sectionState().busy === null;
      }).then(function () { observer.disconnect(); });
    }).then(function () {
      return out;
    });
  });

  // ---- an opened row's detail -------------------------------------------------

  d.scenario('traffic-detail', function () {
    var label = window.routectlTrafficRow;
    var rowId = TABLE + '-' + window.routectlTrafficRowKey;
    return tableShown().then(function () {
      return openRow(rowId);
    }).then(function () {
      var row = byId(rowId);
      return {
        label: rowLabel(row),
        wanted: label,
        requests: parseInt(requestsFigure(row).textContent, 10),
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        detail: detailOf(rowId)
      };
    });
  });

  // ---- every opened row shares one panel layout ------------------------------

  // Where one opened row's panel draws its keys, values and block labels.
  function panelGeometry(rowId) {
    var detail = byId(rowId + '-detail');
    var panel = detail.querySelector('.dpanel');
    return {
      panel_box: box(panel),
      pairs: Array.prototype.map.call(panel.querySelectorAll('.def'), function (def) {
        return {
          term: d.shownText(def.querySelector('dt')),
          term_box: box(def.querySelector('dt')),
          value_box: box(def.querySelector('dd'))
        };
      }),
      blocks: Array.prototype.map.call(panel.querySelectorAll('.dpanel-block'), function (b) {
        var label = b.querySelector('.dpanel-label');
        return {
          label: label ? label.textContent : null,
          label_box: label ? box(label) : null,
          body_box: box(b.querySelector('.dpanel-body'))
        };
      })
    };
  }

  // The rows of `window.routectlTrafficOpen` opened, measured, then the first
  // closed again from its focused toggle (what a keyboard Enter does).
  d.scenario('traffic-panels', function () {
    var open = window.routectlTrafficOpen || [];
    return tableShown().then(function () {
      return open.reduce(function (step, key) {
        return step.then(function () { return openRow(TABLE + '-' + key); });
      }, Promise.resolve());
    }).then(function () {
      var panels = {};
      open.forEach(function (key) { panels[key] = panelGeometry(TABLE + '-' + key); });
      var wrap = byId(TABLE + '-wrap');
      var out = {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways: document.documentElement.scrollWidth > window.innerWidth,
        wrap_box: box(wrap),
        wrap_client_right: wrap.getBoundingClientRect().left + wrap.clientWidth,
        panels: panels
      };
      var first = TABLE + '-' + open[0];
      var toggle = byId(first + '-toggle');
      toggle.focus();
      toggle.click();
      out.closed = {
        focused: document.activeElement === toggle,
        hidden: byId(first + '-detail').hidden,
        expanded: toggle.getAttribute('aria-expanded')
      };
      return out;
    });
  });

  // ---- what each cell and note says ------------------------------------------

  // What one estimated-cost figure shows and says (see the tiles driver).
  function costFigureSeen(fig) {
    if (!fig) { return null; }
    return {
      shown: d.shownText(fig),
      faint: fig.classList.contains('mag-zero'),
      title: fig.title || null,
      name: d.accessibleName(fig)
    };
  }

  // The token figures as drawn, in column order, each with whether it
  // reads faint.
  var TOKEN_CELLS = [3, 4, 5, 6];

  function tokenCells(cells) {
    return TOKEN_CELLS.map(function (i) {
      var fig = cells[i].firstElementChild;
      return {
        text: d.shownText(cells[i]),
        faint: !!fig && fig.classList.contains('mag-zero'),
        unit: textIn(cells[i], '.unit'),
        right_aligned: getComputedStyle(cells[i]).textAlign === 'right'
      };
    });
  }

  function cellObservation(tr) {
    var cells = tr.querySelectorAll('td.num');
    var rate = cells[2].firstElementChild;
    var cost = cells[1];
    var titled = tr.querySelector('th [title]');
    return {
      tokens: tokenCells(cells),
      key: tr.id.slice(TABLE.length + 1),
      label: rowLabel(tr),
      label_title: titled ? titled.title : null,
      toggle_name: byId(tr.id + '-toggle').getAttribute('aria-label'),
      requests: requestsFigure(tr).textContent,
      rate: rate ? rate.textContent : cells[2].textContent,
      rate_class: rate ? Array.prototype.filter.call(rate.classList, function (c) {
        return c !== 'mag-zero' && c !== 'changed';
      }) : [],
      rate_faint: !!rate && rate.classList.contains('mag-zero'),
      rate_color: rate ? getComputedStyle(rate).color : null,
      cost: costFigureSeen(cost.querySelector('.cost-fig')),
      cost_cell: d.shownText(cost)
    };
  }

  // Every row's cells, the column titles, the earlier cost marks, the scope
  // strip's subline, and the opened detail of each row in
  // `window.routectlTrafficOpen` (row keys).
  d.scenario('traffic-observe', function () {
    var open = window.routectlTrafficOpen || [];
    return tableShown().then(function () {
      return open.reduce(function (step, key) {
        return step.then(function () { return openRow(TABLE + '-' + key); });
      }, Promise.resolve());
    }).then(function () {
      var details = {};
      open.forEach(function (key) { details[key] = detailOf(TABLE + '-' + key); });
      var reset = document.getElementById('usage-scope-reset');
      var strip = reset ? reset.closest('.card-head') : null;
      var stripHint = strip ? strip.querySelector('.card-hint') : null;
      var stripTitle = strip ? strip.querySelector('.card-title') : null;
      return {
        rows: rows().map(cellObservation),
        titles: Array.prototype.map.call(
          document.querySelectorAll('#' + TABLE + ' thead th'), function (th) {
            return [th.textContent, th.title || null];
          }),
        sorted_headers: Array.prototype.map.call(
          document.querySelectorAll('#' + TABLE + ' thead th[aria-sort]'), function (th) {
            return th.textContent;
          }),
        visible_text: d.shownText(byId('body-traffic')),
        old_marks: d.oldCostMarks(byId('body-traffic')),
        card_hint: (function () {
          var hint = document.querySelector(SECTION + ' .ovsection > .card-head .card-hint');
          return hint ? hint.textContent : null;
        })(),
        scope_hint: stripHint ? stripHint.textContent : null,
        scope_title: stripTitle ? stripTitle.textContent : null,
        hash: location.hash,
        colors: { fg: colorOf('--fg'), warn: colorOf('--warn'), neg: colorOf('--neg') },
        details: details
      };
    });
  });

  // Where the figure columns sit in the table's scroller, unscrolled.
  d.scenario('traffic-columns-in-view', function () {
    return tableShown().then(function () {
      var wrap = byId(TABLE + '-wrap');
      var box = wrap.getBoundingClientRect();
      var out = {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        overflows: wrap.scrollWidth > wrap.clientWidth,
        scrolled: wrap.scrollLeft,
        columns: []
      };
      Array.prototype.forEach.call(document.querySelectorAll('#' + TABLE + ' thead th'), function (th) {
        var r = th.getBoundingClientRect();
        out.columns.push({ label: th.textContent, in_view: r.left >= box.left && r.right <= box.right });
      });
      return out;
    });
  });

  // ---- the lines under a closed row's Requests figure -------------------------

  // Every closed row as drawn, then the first row of
  // `window.routectlTrafficOpen` opened from its focused toggle (what a
  // keyboard Enter does).
  d.scenario('traffic-ended-lines', function () {
    var rowId = TABLE + '-' + window.routectlTrafficOpen[0];
    return tableShown().then(function () {
      var out = {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways: document.documentElement.scrollWidth > window.innerWidth,
        overflows: byId(TABLE + '-wrap').scrollWidth > byId(TABLE + '-wrap').clientWidth,
        faint: colorOf('--faint'),
        neg: colorOf('--neg'),
        head_right: contentRight(document.querySelector('#' + TABLE + ' thead th.num')),
        rows: rows().map(function (tr) {
          return {
            label: rowLabel(tr),
            cell_right: contentRight(tr.querySelector('td.num')),
            name_box: textBox(tr.querySelector('th')),
            spoken: d.accessibleName(tr.querySelector('td.num')),
            figure_box: box(requestsFigure(tr)),
            lines: endedLines(tr).map(function (line) {
              return { text: line.textContent, box: textBox(line), color: getComputedStyle(line).color };
            }),
            toggle_name: byId(tr.id + '-toggle').computedName,
            closed: byId(tr.id + '-detail').hidden
          };
        })
      };
      var toggle = byId(rowId + '-toggle');
      toggle.focus();
      toggle.click();
      out.opened = {
        focused: document.activeElement === toggle,
        expanded: toggle.getAttribute('aria-expanded'),
        ended: detailOf(rowId).ended,
        lines: endedLines(byId(rowId)).map(function (line) { return line.textContent; })
      };
      return out;
    });
  });

  // ---- the hint of "Not sent" in opened rows -----------------------------------

  // The keyboard stops of the table with every row closed and then with the
  // rows of `window.routectlTrafficOpen` opened, any id used twice, how "Not
  // sent" is named in each opened row and what focus on it shows; then the
  // first row's hint focused across the next answer; last, the boxes of that
  // row's detail beside the same with the name's text alone.
  d.scenario('traffic-not-sent-hint', function () {
    var ids = window.routectlTrafficOpen.map(function (key) { return TABLE + '-' + key; });
    function notSentRow(rowId) {
      return Array.prototype.filter.call(
        byId(rowId + '-detail').querySelectorAll('.traffic-ended .traffic-tally-row'),
        function (row) { return d.shownText(row.children[0]) === 'Not sent'; })[0];
    }
    function focusState(node) {
      return { count: notSentRow(ids[0]).children[1].textContent, hint: d.hintNow(node) };
    }
    var out = { root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize) };
    var node;
    return tableShown().then(function () {
      out.stops_closed = d.tabStops(byId(TABLE).tBodies[0]);
      return ids.reduce(function (step, id) {
        return step.then(function () { return openRow(id); });
      }, Promise.resolve());
    }).then(function () {
      out.stops_open = d.tabStops(byId(TABLE).tBodies[0]);
      var all = Array.prototype.map.call(document.querySelectorAll('[id]'), function (n) { return n.id; });
      out.repeated_ids = all.filter(function (id, i) { return all.indexOf(id) !== i; });
      out.labels = ids.map(function (id) {
        return d.metricLabel(notSentRow(id).children[0], byId(id + '-detail'));
      });
      var name = notSentRow(ids[0]).children[0];
      node = name.querySelector('.hint-label') || name;
      node.focus();
      out.before = focusState(node);
      return d.waitUntil('the second answer', function () { return answersTo.model >= 2; });
    }).then(function () { return d.sleep(200); }).then(function () {
      out.after = focusState(node);
      var detail = byId(ids[0] + '-detail');
      var parts = Array.prototype.slice.call(detail.querySelectorAll('.traffic-tally-row > *')).concat(detail);
      out.boxes = d.boxesWithPlainText(notSentRow(ids[0]).children[0], parts);
      return out;
    });
  });

  // Where the text of `node` is drawn, not the node's own box.
  function textBox(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    return box(range);
  }

  // The right edge of what `cell` can hold, inside its padding.
  function contentRight(cell) {
    return cell.getBoundingClientRect().right - parseFloat(getComputedStyle(cell).paddingRight);
  }

  // ---- a column head's hint --------------------------------------------------

  // Every sortable head by its column id: how it is named and what keyboard
  // focus on its button shows.
  d.scenario('traffic-head-hints', function () {
    return tableShown().then(function () {
      var out = {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        heads: {}
      };
      Array.prototype.forEach.call(document.querySelectorAll('#' + TABLE + ' .sort-btn'), function (btn) {
        var th = btn.closest('th');
        out.heads[btn.id.slice((TABLE + '-sort-k').length)] = d.metricLabel(th, th);
      });
      return out;
    });
  });

  // How far the hint sits above the focused cost head, with the head's top:
  // at first, after a refresh once something above the table has pushed it
  // down, then whether the hint is still open once an answer with no rows has
  // taken the table away.
  var PUSH_PX = 60;
  d.scenario('traffic-hint-follows', function () {
    var hint = document.getElementById('hint');
    function place() {
      var top = byId(TABLE + '-sort-kcost').getBoundingClientRect().top;
      return { open: hint.matches(':popover-open'), head_top: top,
        gap: top - hint.getBoundingClientRect().bottom };
    }
    var out = {};
    var pushedAt;
    return tableShown().then(function () {
      var body = byId('body-traffic');
      body.closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
      byId(TABLE + '-sort-kcost').focus();
      out.first = place();
      var push = document.createElement('div');
      push.style.height = PUSH_PX + 'px';
      body.parentNode.insertBefore(push, body);
      pushedAt = answersTo.model;
      return d.waitUntil('the refresh after the push', function () { return answersTo.model > pushedAt; });
    }).then(function () { return d.sleep(200); }).then(function () {
      out.pushed = place();
      return d.waitUntil('the empty answer', function () { return !document.getElementById(TABLE); });
    }).then(function () {
      out.open_after = hint.matches(':popover-open');
      return out;
    });
  });

  // ---- the token columns sort ------------------------------------------------

  // Each column of `window.routectlTrafficSorts` (sort ids) clicked twice:
  // the row order and every row's token figures after the ascending click
  // and after the descending one.
  function sortedState(id, dir) {
    var btn = byId(TABLE + '-sort-k' + id);
    return d.waitUntil(id + ' ' + dir, function () {
      return btn.parentNode.getAttribute('aria-sort') === dir;
    }).then(function () {
      return {
        hash: location.hash,
        rows: rows().map(function (tr) {
          return { label: rowLabel(tr), tokens: tokenCells(tr.querySelectorAll('td.num')) };
        })
      };
    });
  }

  d.scenario('traffic-token-sorts', function () {
    var ids = window.routectlTrafficSorts || [];
    var out = {};
    return tableShown().then(function () {
      return ids.reduce(function (step, id) {
        return step.then(function () {
          byId(TABLE + '-sort-k' + id).click();
          return sortedState(id, 'ascending');
        }).then(function (asc) {
          out[id] = { asc: asc };
          byId(TABLE + '-sort-k' + id).click();
          return sortedState(id, 'descending');
        }).then(function (desc) {
          out[id].desc = desc;
        });
      }, Promise.resolve());
    }).then(function () { return out; });
  });

  // A custom property resolved to the color a node painted in it computes.
  function colorOf(prop) {
    var probe = document.createElement('span');
    probe.style.color = 'var(' + prop + ')';
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }

  // ---- a failed read -----------------------------------------------------

  function failureCard() {
    var card = document.querySelector(SECTION + ' .unavailable-msg');
    if (!card) { return null; }
    var code = card.querySelector('.unavailable-code');
    return {
      text: card.textContent,
      lead: card.firstChild.nodeType === 3 ? card.firstChild.textContent : null,
      code: code ? code.textContent : null
    };
  }

  d.scenario('traffic-read-failed', function () {
    return d.waitUntil('the failed-read card', failureCard, 40000).then(function () {
      return { card: failureCard(), table: !!document.getElementById(TABLE) };
    });
  });

  // The pressed grouping beside what stands under it: the section's title, its
  // table's row names or null, and its failed-read card or null.
  function groupingSeen() {
    var pressed = document.querySelector('.gbbtn[aria-pressed="true"]');
    var section = document.querySelector(SECTION);
    return {
      pressed: pressed ? pressed.textContent : null,
      title: section ? textIn(section, '.card-title') : null,
      rows: document.getElementById(TABLE) ? rows().map(rowLabel) : null,
      monospace: document.getElementById(TABLE) ? rows().filter(function (tr) {
        return /monospace/.test(getComputedStyle(tr.querySelector('th')).fontFamily);
      }).map(rowLabel) : null,
      card: failureCard()
    };
  }

  // From the opening grouping to each of `routectlTrafficSteps` in turn, each
  // `[grouping, what to wait for ('card' or 'table')]`: the view once it has
  // settled, and every repaint on the way as `seen`. With
  // `routectlTrafficStop` set, the page is then refused by the daemon and
  // observed once more.
  d.scenario('traffic-switch-groupings', function () {
    var out = { steps: [], seen: [] };
    var observer = new MutationObserver(function () { out.seen.push(groupingSeen()); });
    var step = tableShown().then(function () {
      out.first = groupingSeen();
      observer.observe(byId('pane-traffic'), { subtree: true, childList: true, attributes: true });
    });
    window.routectlTrafficSteps.forEach(function (want) {
      step = step.then(function () {
        byId('usage-groupby-k' + want[0]).click();
        return d.waitUntil(want.join(': '), function () {
          var s = groupingSeen();
          return want[1] === 'card' ? !!s.card : !!s.rows;
        });
      }).then(function () { out.steps.push(groupingSeen()); });
    });
    return step.then(function () {
      if (!window.routectlTrafficStop) { return null; }
      window.fetch = function () { return Promise.resolve(new Response('{}', { status: 403 })); };
      return d.waitUntil('the stopped page', function () {
        return /^Polling stopped/.test(byId('banner').textContent);
      }).then(function () { out.stopped = groupingSeen(); });
    }).then(function () {
      observer.disconnect();
      return out;
    });
  });

  // The names a grouping's rows show, busiest first and then sorted by name,
  // with what each row's toggle is called and how the picker fits.
  d.scenario('traffic-names', function () {
    var out = {};
    return tableShown().then(function () {
      out.view = groupingSeen();
      out.toggles = rows().map(function (tr) {
        return tr.querySelector('.exp-btn').getAttribute('aria-label');
      });
      out.picker = Array.prototype.map.call(document.querySelectorAll('.gbbtn'), function (b) {
        return { text: b.textContent, box: box(b) };
      });
      out.inner_width = window.innerWidth;
      out.page_scrolls_sideways = document.documentElement.scrollWidth > window.innerWidth;
      byId(TABLE + '-sort-kgroup').click();
      return d.waitUntil('the sort by name', function () {
        return byId(TABLE + '-sort-kgroup').parentNode.getAttribute('aria-sort') !== null;
      });
    }).then(function () {
      out.sorted = rows().map(rowLabel);
      out.sort = byId(TABLE + '-sort-kgroup').parentNode.getAttribute('aria-sort');
      return out;
    });
  });

  // ---- first-load layout shift ------------------------------------------------

  // A layout-shift score over the Traffic pane from the first paint until the
  // table is drawn and two more aggregate rounds have landed, by the CLS
  // formula: at each repaint, every element that was already drawn and moved
  // adds the share of the viewport its old and new boxes cover, times the
  // distance it moved over the viewport's larger side. Computed here rather
  // than read from layout-shift entries, which headless Chrome under virtual
  // time does not report for frames after the load. With
  // `window.routectlTrafficPlant` set, a 700 px block sits under the section
  // from the first paint, the way the old routing sections did.
  function shiftScorer(root) {
    var seen = new Map();
    var score = 0;
    function measure() {
      var vw = window.innerWidth, vh = window.innerHeight;
      var area = 0, distance = 0;
      var now = new Map();
      Array.prototype.forEach.call(root.querySelectorAll('*'), function (node) {
        var r = node.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) { return; }
        now.set(node, r);
        var was = seen.get(node);
        if (!was) { return; }
        var moved = Math.max(Math.abs(r.top - was.top), Math.abs(r.left - was.left));
        if (moved < 1 || was.top >= vh) { return; }
        distance = Math.max(distance, moved / Math.max(vw, vh));
        var top = Math.max(0, Math.min(was.top, r.top));
        var bottom = Math.min(vh, Math.max(was.bottom, r.bottom));
        var left = Math.max(0, Math.min(was.left, r.left));
        var right = Math.min(vw, Math.max(was.right, r.right));
        if (bottom > top && right > left) { area += (bottom - top) * (right - left); }
      });
      score += Math.min(1, area / (vw * vh)) * distance;
      seen = now;
    }
    var observer = new MutationObserver(measure);
    measure();
    observer.observe(root, { subtree: true, childList: true, characterData: true, attributes: true });
    return {
      stop: function () { observer.disconnect(); measure(); return score; }
    };
  }

  d.scenario('traffic-layout-shift', function () {
    var pane = byId('pane-traffic');
    if (window.routectlTrafficPlant) {
      var plant = document.createElement('div');
      plant.className = 'traffic-plant';
      plant.style.height = '700px';
      plant.textContent = 'planted';
      pane.appendChild(plant);
    }
    var scorer = shiftScorer(pane);
    return tableShown().then(function () {
      return d.waitFor('/status', 2);
    }).then(function () {
      return { first_load: scorer.stop() };
    });
  });
})(window.routectlDriver);
