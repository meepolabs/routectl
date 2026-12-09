// ---- scenarios: the Models card's price-table note ----------------------
//
// Test-only snippet injected after page_browser_driver.js. A preceding
// snippet sets `window.routectlConfigPrices = { mode, date, otherDate }`;
// the scenario rewrites the served config panel's price sources to that
// mode, then reports the note above the Models table and every price pair
// of every model row (read from the detail rows, open or not).
//
//   shipped  every table-priced field comes from the shipped table, `date`
//   mixed    as served, but the first table-priced field of the last model
//            comes from the shipped table, `otherDate`
//   none     no field comes from a table (each turns unknown)
(function (d) {
  'use strict';

  var TABLE_SOURCES = ['refreshed', 'shipped'];

  function isTablePriced(p) {
    return TABLE_SOURCES.indexOf(p.source) >= 0 && p.per_mtok !== null;
  }

  function rewritePrices(models, opts) {
    if (opts.mode === 'shipped') {
      models.forEach(function (m) {
        m.prices.filter(isTablePriced).forEach(function (p) {
          p.source = 'shipped';
          p.table_date = opts.date;
        });
      });
    } else if (opts.mode === 'mixed') {
      var last = models[models.length - 1];
      var first = last.prices.filter(isTablePriced)[0];
      if (!first) { throw new Error('the last model has no table-priced field'); }
      first.source = 'shipped';
      first.table_date = opts.otherDate;
    } else if (opts.mode === 'none') {
      models.forEach(function (m) {
        m.prices.filter(isTablePriced).forEach(function (p) {
          p.source = 'unknown';
          p.per_mtok = null;
          p.table_date = null;
        });
      });
    }
  }

  // How many lines the note's text is drawn on: the distinct tops of its
  // text runs, a code chip's padding inside the same slack.
  var LINE_SLACK_PX = 6;

  function textLines(node) {
    var tops = [];
    var walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    for (var t = walker.nextNode(); t; t = walker.nextNode()) {
      var range = document.createRange();
      range.selectNodeContents(t);
      Array.prototype.forEach.call(range.getClientRects(), function (r) {
        if (r.width <= 0 || r.height <= 0) { return; }
        if (!tops.some(function (top) { return Math.abs(top - r.top) <= LINE_SLACK_PX; })) {
          tops.push(r.top);
        }
      });
    }
    return tops.length;
  }

  function codeChip(code) {
    return {
      text: code.textContent,
      cls: code.className,
      copy: code.hasAttribute('data-copy'),
      tab_index: code.tabIndex
    };
  }

  function modelPrices(tbl) {
    return Array.prototype.map.call(tbl.querySelectorAll('tr.exp-row'), function (tr) {
      var detail = document.getElementById(tr.id + '-detail');
      return {
        model: tr.children[1].textContent,
        pairs: Array.prototype.map.call(detail.querySelectorAll('.deflist .def'), function (def) {
          return {
            label: def.querySelector('dt').textContent,
            value: def.querySelector('dd').textContent
          };
        }).filter(function (pair) { return pair.label.indexOf('$/Mtok') >= 0; })
      };
    });
  }

  // Each model's value for the detail pair labelled `label`, where it has one.
  function modelPairs(tbl, label) {
    var out = [];
    Array.prototype.forEach.call(tbl.querySelectorAll('tr.exp-row'), function (tr) {
      var detail = document.getElementById(tr.id + '-detail');
      Array.prototype.forEach.call(detail.querySelectorAll('.deflist .def'), function (def) {
        if (def.querySelector('dt').textContent === label) {
          out.push({ model: tr.children[1].textContent, value: def.querySelector('dd').textContent });
        }
      });
    });
    return out;
  }

  d.scenario('config-price-note', function () {
    var opts = window.routectlConfigPrices || { mode: 'served' };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      rewritePrices(agg.panels.config.data.models, opts);
      return JSON.stringify(agg);
    });
    return d.waitForElement('config-price-note').then(function (note) {
      var wrap = document.getElementById('config-models-wrap');
      return {
        note: note.textContent,
        note_lines: textLines(note),
        note_class: note.className,
        note_before_table: !!wrap && wrap.parentNode === note.parentNode &&
          !!(note.compareDocumentPosition(wrap) & Node.DOCUMENT_POSITION_FOLLOWING),
        codes: Array.prototype.map.call(note.querySelectorAll('code'), codeChip),
        models: modelPrices(document.getElementById('config-models')),
        windows: modelPairs(document.getElementById('config-models'), 'Context window'),
        detail_text: Array.prototype.map.call(
          document.querySelectorAll('#config-models .detail-row'),
          function (row) { return row.textContent; }).join('\n')
      };
    });
  });
})(window.routectlDriver);
