// ---- scenarios: the Doctor view -------------------------------------------
//
// Test-only snippet injected after page_browser_driver.js. A row a test
// supplies arrives as `window.routectlDoctorRow`, set by a snippet ahead of
// this one. Every wait is on a page state or an answer count.
(function (d) {
  'use strict';

  var ITEM_ID = /^(now|doctor)-attention-(.*)$/;

  function itemsIn(bodyId) {
    return Array.prototype.slice.call(
      document.querySelectorAll('#' + bodyId + ' .attn-item'));
  }

  function waitForItems(bodyId) {
    return d.waitUntil('attention items in #' + bodyId, function () {
      return itemsIn(bodyId).length > 0;
    });
  }

  // The item ids drawn in one view, with the view's prefix taken off.
  function keysIn(bodyId) {
    return itemsIn(bodyId).map(function (row) {
      var m = ITEM_ID.exec(row.id);
      return m ? { prefix: m[1], key: m[2] } : { prefix: null, key: row.id };
    });
  }

  function duplicateIds() {
    var seen = Object.create(null);
    var dups = [];
    Array.prototype.forEach.call(document.querySelectorAll('[id]'), function (node) {
      if (seen[node.id]) { dups.push(node.id); }
      seen[node.id] = true;
    });
    return dups;
  }

  function textOrNull(selector) {
    var node = document.querySelector(selector);
    return node ? node.textContent : null;
  }

  // A row of the report card as `name: value`, or null when it is not drawn.
  function rowText(key) {
    var row = document.getElementById('doctor-row-' + key);
    return row ? row.querySelector('dt').textContent + ': ' + row.querySelector('dd').textContent : null;
  }

  // Every /status answer carries the attention panel of the first one, so
  // both views draw their lists from one payload whichever round each read.
  // Setting `clear` serves that panel with nothing in it from then on.
  function freezeAttention() {
    var frozen = { panel: null, clear: false };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      if (!frozen.panel) { frozen.panel = agg.panels.attention; }
      agg.panels.attention = frozen.clear ? clearedAttention(frozen.panel) : frozen.panel;
      return JSON.stringify(agg);
    });
    return frozen;
  }

  function clearedAttention(panel) {
    var cleared = JSON.parse(JSON.stringify(panel));
    cleared.data.items = [];
    Object.keys(cleared.data.counts).forEach(function (key) { cleared.data.counts[key] = 0; });
    return cleared;
  }

  // The Doctor list's items as drawn, from an answer whose recovered item
  // carries a fix command (the daemon may send one): each item's form, its
  // shown text and accessible name, and every code element in it.
  d.scenario('doctor-recovered-form', function () {
    var served = { recovered: null };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.attention.data.items.forEach(function (item) {
        if (item.state === 'recovered') {
          item.fix = 'routectl check --recovered-probe';
          served.recovered = item;
        }
      });
      return JSON.stringify(agg);
    });
    return d.waitForElement('tab-doctor').then(function (tab) {
      tab.click();
      return waitForItems('body-doctor');
    }).then(function () {
      return {
        served: served.recovered,
        items: itemsIn('body-doctor').map(function (row) {
          return {
            class_name: row.className,
            shown: row.innerText,
            name: d.accessibleName(row),
            codes: Array.prototype.map.call(row.querySelectorAll('code'), function (c) {
              return c.textContent;
            })
          };
        })
      };
    });
  });

  function attentionSectionNode() {
    return document.querySelector('#body-doctor [data-source="attention"]');
  }

  // The Doctor section head over the attention list: its tally (each part's
  // severity and figure, and their sum), its accessible name, and the tab
  // badge beside it (as shown, and its text and hidden state read apart, so
  // a hidden badge's text is seen too).
  function doctorHead() {
    var section = attentionSectionNode();
    var head = section && section.querySelector('.card-head');
    var parts = head ? Array.prototype.map.call(head.querySelectorAll('.attn-count'), function (n) {
      return { severity: n.getAttribute('data-severity'), figure: n.querySelector('.attn-count-n').textContent };
    }) : [];
    var badge = document.getElementById('badge-doctor');
    return {
      count: head ? String(parts.reduce(function (sum, p) { return sum + Number(p.figure); }, 0)) : null,
      parts: parts,
      name: head ? d.accessibleName(head) : null,
      badge: badge.hidden ? null : badge.textContent,
      badge_text: badge.textContent,
      badge_hidden: badge.hidden,
      clear_line: section ? section.querySelectorAll('.attn-clear').length : null,
      head_lines: section ? section.querySelectorAll('.card-head').length : null
    };
  }

  // Now draws its list, then the Doctor tab is opened and draws its own;
  // both stay in the document, the Now pane hidden. The attention panel is
  // then served empty and the Doctor head read again.
  d.scenario('doctor-same-list', function () {
    var frozen = freezeAttention();
    var out = {};
    return waitForItems('body-now').then(function () {
      document.getElementById('tab-doctor').click();
      return waitForItems('body-doctor');
    }).then(function () {
      out.now = keysIn('body-now');
      out.doctor = keysIn('body-doctor');
      out.duplicate_ids = duplicateIds();
      out.active = doctorHead();
      out.served_counts = frozen.panel.data.counts;
      out.served_keys = frozen.panel.data.items.map(function (item) { return item.key; });
      out.doctor_findings = document.querySelectorAll('#body-doctor .docfinding').length;
      out.doctor_text = document.getElementById('body-doctor').textContent;
      out.old_headline_unit = !!document.querySelector('#body-doctor [data-unit="headline"]');
      frozen.clear = true;
      return d.waitUntil('the doctor attention list emptied', function () {
        return itemsIn('body-doctor').length === 0;
      });
    }).then(function () {
      out.healthy = doctorHead();
      out.healthy_text = attentionSectionNode().textContent;
      return out;
    });
  });

  // The report's checks all pass while the attention list has items, then
  // the attention panel is served empty, then a finding joins them, then the
  // report holds no passed check, then none at all: the card's checks row is
  // read each time.
  d.scenario('doctor-checks-row', function () {
    var frozen = freezeAttention();
    var findings = null;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.doctor.data.report.findings = findings;
      return JSON.stringify(agg);
    });
    var pass = window.routectlDoctorRow.pass;
    var warn = window.routectlDoctorRow.warn;
    findings = pass;
    function checks() {
      var value = document.querySelector('#doctor-row-checks dd');
      var passes = value.querySelector('#doctor-passes > summary');
      return {
        badge: doctorHead().badge,
        name: textOrNull('#doctor-row-checks dt'),
        said: passes ? passes.textContent : value.textContent,
        opens: !!passes,
        font: getComputedStyle(value).fontFamily,
        ui_font: getComputedStyle(document.body).fontFamily,
        findings: document.querySelectorAll('#body-doctor .docfinding').length
      };
    }
    function serve(list, label, test) {
      findings = list;
      return d.waitUntil(label, test).then(checks);
    }
    var out = {};
    return d.waitUntil('checks beside attention items', function () {
      return itemsIn('body-doctor').length > 0 && document.querySelector('#doctor-row-checks');
    }).then(function () {
      out.active = checks();
      frozen.clear = true;
      return d.waitUntil('no attention item', function () { return itemsIn('body-doctor').length === 0; });
    }).then(function () {
      out.healthy = checks();
      return serve(pass.concat(warn), 'a finding', function () { return checks().findings === 1; });
    }).then(function (r) {
      out.some = r;
      return serve(warn, 'no passed check', function () { return !checks().opens; });
    }).then(function (r) {
      out.none_passed = r;
      return serve([], 'no check', function () { return checks().findings === 0; });
    }).then(function (r) { out.no_checks = r; return out; });
  });

  // The doctor panel's reachability replaced by the row's list, then by the
  // row's `next` list, which carries a verdict this build does not know. Each
  // verdict row is read as its label beside its figure.
  d.scenario('doctor-reach', function () {
    var row = window.routectlDoctorRow;
    var state = { list: row.reachability };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.doctor.data.reachability = state.list;
      return JSON.stringify(agg);
    });
    var out = {};
    return d.waitUntil('the reachability rows', function () {
      return document.querySelector('#body-doctor .docreach') && document.getElementById('doctor-row-lanes');
    }).then(function (block) {
      var name = block.querySelector('dt');
      var values = block.querySelectorAll('.docreach-value');
      out.lead = name.firstChild.nodeValue;
      out.rows = Array.prototype.map.call(block.querySelectorAll('.docreach-label'),
        function (label, i) {
          var value = values[i];
          return {
            label: label.textContent,
            value: value.textContent,
            zero: value.classList.contains('mag-zero'),
            same_line: Math.abs(label.getBoundingClientRect().top -
              value.getBoundingClientRect().top) <= 2,
            top: Math.round(label.getBoundingClientRect().top),
            value_right: Math.round(value.getBoundingClientRect().right)
          };
        });
      out.title = name.title;
      out.name = d.accessibleName(name);
      out.line_font = values.length ? getComputedStyle(values[0]).fontFamily : null;
      out.figures = values.length ? getComputedStyle(values[0]).fontVariantNumeric : null;
      out.ui_font = getComputedStyle(document.body).fontFamily;
      state.list = row.next;
      return d.waitUntil('the doctor section after an unknown verdict', function () {
        return !document.querySelector('#body-doctor .docreach');
      });
    }).then(function () {
      var section = document.querySelector('#doctor-report [data-source="doctor"]');
      out.after = section.textContent;
      out.after_error = !!section.querySelector('.unavailable-msg');
      return out;
    });
  });

  // The doctor report's findings replaced by the row's list on every answer;
  // each finding card is read back beside the remediation the page was
  // served for it.
  d.scenario('doctor-remediations', function () {
    var row = window.routectlDoctorRow;
    var served = { findings: null };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.doctor.data.report.findings = row.findings;
      var out = JSON.stringify(agg);
      served.findings = JSON.parse(out).panels.doctor.data.report.findings;
      return out;
    });
    return d.waitUntil(row.findings.length + ' doctor findings', function () {
      return document.querySelectorAll('#body-doctor .docfinding').length === row.findings.length &&
        itemsIn('body-doctor').length > 0;
    }).then(function () {
      var findings = document.querySelector('#body-doctor [data-unit="findings"]');
      var cards = Array.prototype.map.call(
        document.querySelectorAll('#body-doctor .docfinding'), function (card) {
          var text = card.querySelector('.docfix-text');
          return {
            label: card.querySelector('.docfix-label') ? card.querySelector('.docfix-label').textContent : null,
            detail: card.querySelector('.docfinding-detail').textContent,
            text: text ? text.textContent : null,
            codes: Array.prototype.map.call(card.querySelectorAll('.docfix code'), function (c) {
              return { text: c.textContent, tab_index: c.tabIndex };
            })
          };
        });
      var fixes = Array.prototype.map.call(
        document.querySelectorAll('#body-doctor .attn-fix-code'), function (c) {
          return { tag: c.tagName.toLowerCase(), text: c.textContent, tab_index: c.tabIndex };
        });
      var head = findings.querySelector(':scope > .card-head');
      return {
        cards: cards,
        served: served.findings,
        fixes: fixes,
        findings_title: head.querySelector('.card-title').textContent,
        findings_hint: head.querySelector('.card-hint') ? head.querySelector('.card-hint').textContent : null
      };
    });
  });
  // The doctor report's findings replaced by the row's list on every answer.
  // The passed checks are read closed, then the disclosure and the row's
  // two kinds are opened and read again after two more answers.
  d.scenario('doctor-pass-kinds', function () {
    var row = window.routectlDoctorRow;
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.doctor.data.report.findings = row.findings;
      return JSON.stringify(agg);
    });
    function kinds() {
      return Array.prototype.map.call(
        document.querySelectorAll('#doctor-passes .docpass-kind'), function (kind) {
          var entries = Array.prototype.map.call(kind.querySelectorAll('.docpass'),
            function (entry) {
              var names = Array.prototype.slice.call(entry.querySelectorAll('.docpass-name'));
              var detail = entry.querySelector('.docpass-detail');
              return {
                id: entry.id,
                names: names.map(function (n) { return n.textContent; }),
                name_lefts: names.map(function (n) {
                  return Math.round(n.getBoundingClientRect().left);
                }),
                shared: entry.classList.contains('docpass--shared'),
                detail: detail.textContent,
                detail_first: entry.firstChild === detail,
                detail_left: Math.round(detail.getBoundingClientRect().left),
                detail_bottom: Math.round(detail.getBoundingClientRect().bottom),
                name_tops: names.map(function (n) {
                  return Math.round(n.getBoundingClientRect().top);
                }),
                left: Math.round(entry.getBoundingClientRect().left),
                detail_width: kind.open ? detail.getBoundingClientRect().width : null
              };
            });
          return {
            id: kind.id,
            open: kind.open,
            summary: kind.querySelector('summary').textContent,
            count: kind.querySelector('.docpass-count').textContent,
            entries: entries
          };
        });
    }
    var out = {};
    return d.waitUntil('the passed checks', function () {
      return document.querySelector('#doctor-passes .docpass-kind') &&
        document.querySelectorAll('#body-doctor .docfinding').length > 0;
    }).then(function () {
      var passes = document.getElementById('doctor-passes');
      out.inner_width = window.innerWidth;
      out.summary = passes.querySelector(':scope > summary').textContent;
      out.closed = { open: passes.open, kinds: kinds() };
      out.passes_text = passes.textContent;
      out.findings_text = Array.prototype.map.call(
        document.querySelectorAll('#body-doctor .docfinding'),
        function (card) { return card.textContent; });
      out.finding_kinds = Array.prototype.map.call(
        document.querySelectorAll('#body-doctor [data-unit="findings"] .dockind'),
        function (kind) {
          return {
            id: kind.id,
            title: kind.querySelector('.dockind-title').textContent,
            names: Array.prototype.map.call(kind.querySelectorAll('.docfinding-name'),
              function (n) { return n.textContent; })
          };
        });
      function type(n) {
        var cs = getComputedStyle(n);
        return { size: cs.fontSize, weight: cs.fontWeight, transform: cs.textTransform };
      }
      var findingHead = document.querySelector('#body-doctor .dockind-title');
      var passHead = document.querySelector('#doctor-passes .docpass-kind > summary');
      out.heading_type = {
        finding: findingHead ? type(findingHead) : null,
        pass: passHead ? type(passHead) : null
      };
      passes.open = true;
      var prices = document.getElementById('doctor-passes-kpricing');
      var link = prices ? prices.querySelector('a.view-link') : null;
      out.prices_line = prices ? {
        text: prices.textContent,
        is_disclosure: prices.tagName === 'DETAILS',
        link_view: link ? link.getAttribute('data-arg') : null
      } : null;
      row.open.forEach(function (id) { document.getElementById(id).open = true; });
      out.opened = kinds();
      out.subject_texts = Array.prototype.map.call(
        document.querySelectorAll('#body-doctor .docpass-name'),
        function (n) { return n.textContent; });
      return d.waitFor('/status', 2);
    }).then(function () {
      out.after = { open: document.getElementById('doctor-passes').open, kinds: kinds() };
      return out;
    });
  });

  // Every passed-check kind opened, then each kind read: the left edge of
  // every check name in it, and each shared sentence's box beside the boxes
  // of the names under it. The served report's passes are kept so the drawn
  // sentences can be compared with them.
  d.scenario('doctor-pass-columns', function () {
    var served = { findings: null };
    d.rewrite(function (url, text) {
      if (url.pathname === '/status') {
        served.findings = JSON.parse(text).panels.doctor.data.report.findings;
      }
      return text;
    });
    function box(n) {
      var r = n.getBoundingClientRect();
      return { left: Math.round(r.left), top: Math.round(r.top), bottom: Math.round(r.bottom),
        right: Math.round(r.right) };
    }
    return d.waitUntil('the passed checks', function () {
      return served.findings && document.querySelector('#doctor-passes .docpass-kind');
    }).then(function () {
      document.getElementById('doctor-passes').open = true;
      Array.prototype.forEach.call(document.querySelectorAll('#doctor-passes .docpass-kind'),
        function (kind) { kind.open = true; });
      return d.sleep(300);
    }).then(function () {
      return {
        inner_width: window.innerWidth,
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        served: served.findings,
        sections: Array.prototype.map.call(document.querySelectorAll('#doctor-passes .docpass-kind'),
          function (kind) {
            return {
              id: kind.id,
              name_lefts: Array.prototype.map.call(kind.querySelectorAll('.docpass-name'),
                function (n) { return box(n).left; }),
              rows: Array.prototype.map.call(kind.querySelectorAll('.docpass'), function (row) {
                var sentence = row.querySelector('.docpass-sentence');
                var detail = row.querySelector('.docpass-detail');
                return {
                  names: Array.prototype.map.call(row.querySelectorAll('.docpass-name'),
                    function (n) { return n.textContent; }),
                  name_boxes: Array.prototype.map.call(row.querySelectorAll('.docpass-name'), box),
                  detail: detail ? detail.textContent : null,
                  detail_box: detail ? box(detail) : null,
                  sentence: sentence ? box(sentence) : null,
                  sentence_color: sentence ? getComputedStyle(sentence).color : null,
                  name_color: getComputedStyle(row.querySelector('.docpass-name')).color
                };
              })
            };
          })
      };
    });
  });

  // The Models view is drawn first, then the Doctor tab; both stay in the
  // document. Every models payload served is kept, so the test can check
  // the premise that its lanes outnumber its causes.
  d.scenario('doctor-model-problems', function () {
    var served = { rows: null };
    d.rewrite(function (url, text) {
      if (url.pathname === '/status') { served.rows = JSON.parse(text).panels.models.data.rows; }
      return text;
    });
    return d.waitUntil('models lanes drawn', function () {
      var body = document.getElementById('body-models');
      return !!document.getElementById('models-lanes') && !body.querySelector('.skeleton');
    }).then(function () {
      document.getElementById('tab-doctor').click();
      return d.waitUntil('the doctor model-problem count', function () {
        return document.querySelector('#body-doctor .docmodels-count');
      });
    }).then(function () {
      var link = document.querySelector('#body-doctor .docmodels a');
      var badge = document.getElementById('badge-models');
      return {
        cause_lines: document.querySelectorAll('#body-models .models-cause').length,
        models_badge: badge.hidden ? null : badge.textContent,
        doctor_count: document.querySelector('#body-doctor .docmodels-count').textContent,
        doctor_lanes: textOrNull('#body-doctor .docmodels-lanes'),
        doctor_line: rowText('models'),
        link_action: link ? link.getAttribute('data-arg') : null,
        served_rows: served.rows
      };
    });
  });

  // Calm: every models row ok with no cause, and every capability-write
  // counter at zero. Then one write counter goes nonzero and one lane
  // carries a cause. Each state's quiet lines are read.
  d.scenario('doctor-quiet-lines', function () {
    var state = { calm: true };
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var rows = agg.panels.models.data.rows;
      rows.forEach(function (row) { row.state = 'ok'; row.cause_key = null; });
      var writes = agg.panels.doctor.data.capability_writes;
      Object.keys(writes).forEach(function (k) { writes[k] = 0; });
      if (!state.calm) {
        rows[0].state = 'breaker_open';
        rows[0].cause_key = 'route_circuit_open:' + rows[0].provider;
        writes.write_errors = 2;
      }
      return JSON.stringify(agg);
    });
    function quiet() {
      var body = document.getElementById('body-doctor');
      var writesCard = Array.prototype.filter.call(body.querySelectorAll('.card'), function (c) {
        var t = c.querySelector(':scope > .card-head .card-title');
        return t && t.textContent === 'Capability writes';
      })[0];
      return {
        model_line: rowText('models'),
        writes_line: rowText('writes'),
        writes_hint: writesCard ? writesCard.querySelector('.card-hint').textContent : null,
        writes_counters: writesCard ? writesCard.querySelectorAll('.doccount').length : 0
      };
    }
    var out = {};
    return d.waitUntil('the calm doctor lines', function () {
      return document.querySelector('#doctor-row-writes');
    }).then(function () {
      out.calm = quiet();
      state.calm = false;
      return d.waitUntil('the doctor lines after a failure', function () {
        return document.querySelector('#body-doctor .docmodels') &&
          !document.querySelector('#doctor-row-writes');
      });
    }).then(function () {
      out.failing = quiet();
      return out;
    });
  });

  // ---- the whole view, state by state --------------------------------------

  // What every /status and /status/problems answer is rewritten to: `panels`
  // changes the aggregate's panels, `problems` the problem list, `refused`
  // answers 503 on the paths it names.
  var served = { panels: null, problems: null, refused: [] };

  function serveStates() {
    d.rewrite(function (url, text) {
      if (url.pathname === '/status' && served.panels) {
        var agg = JSON.parse(text);
        served.panels(agg.panels);
        return JSON.stringify(agg);
      }
      if (url.pathname === '/status/problems' && served.problems) {
        var env = JSON.parse(text);
        return JSON.stringify(served.problems(env) || env);
      }
      return text;
    });
    var pageFetch = window.fetch;
    window.fetch = function (input, init) {
      var path = new URL(String(input), location.href).pathname;
      return pageFetch(input, init).then(function (resp) {
        return served.refused.indexOf(path) >= 0 ? new Response('', { status: 503 }) : resp;
      });
    };
  }

  function calmAttention(panels) { panels.attention = clearedAttention(panels.attention); }

  function calmWrites(panels) {
    var writes = panels.doctor.data.capability_writes;
    Object.keys(writes).forEach(function (k) { writes[k] = 0; });
  }

  function passedOnly(panels) {
    var report = panels.doctor.data.report;
    report.findings = report.findings.filter(function (f) { return f.status === 'Pass'; });
  }

  function oneModelProblem(panels) {
    panels.models.data.rows.forEach(function (row, i) {
      row.state = i ? 'ok' : 'breaker_open';
      row.cause_key = i ? null : 'route_circuit_open:' + row.provider;
    });
  }

  function endPaneEntrance() {
    document.getElementById('pane-doctor').getAnimations().forEach(function (a) { a.finish(); });
  }

  function shownBox(node) {
    var r = node.getBoundingClientRect();
    return { left: Math.round(r.left), top: Math.round(r.top), bottom: Math.round(r.bottom) };
  }

  // The view as drawn: each section's title and place, each row's name, value
  // and place, in document order, and what a failed read drew where.
  function drawnView() {
    endPaneEntrance();
    var body = document.getElementById('body-doctor');
    function seen(node) { return node.getClientRects().length > 0; }
    var titles = Array.prototype.filter.call(body.querySelectorAll('h2.card-title'), function (n) {
      return seen(n) && !n.closest('.docrows');
    });
    var rows = Array.prototype.filter.call(body.querySelectorAll('.docrows .def'), seen);
    var head = body.querySelector('[data-source="attention"] .card-head');
    return {
      titles: titles.map(function (n) { return n.textContent; }),
      title_boxes: titles.map(shownBox),
      rows: rows.map(function (row) {
        var dd = row.querySelector('dd');
        return { id: row.id, name: row.querySelector('dt').firstChild.nodeValue, value: dd.textContent,
          name_box: shownBox(row.querySelector('dt')), value_box: shownBox(dd),
          box: shownBox(row) };
      }),
      attention_head: head ? head.textContent.trim() : null,
      attention_clear: textOrNull('#body-doctor .attn-clear'),
      attention_items: itemsIn('body-doctor').length,
      errors: Array.prototype.map.call(body.querySelectorAll('.unavailable-msg'), function (n) {
        var section = n.closest('[data-source]');
        var title = section.querySelector('.card-title');
        return { source: section.getAttribute('data-source'), in_card: !!n.closest('#doctor-report'),
          title: title ? title.textContent : null };
      }),
      stale: Array.prototype.map.call(body.querySelectorAll('.section--stale'), function (n) {
        return n.getAttribute('data-source');
      }),
      skeletons: body.querySelectorAll('.skeleton').length,
      report_shown: !!document.querySelector('#doctor-report') &&
        seen(document.getElementById('doctor-report')),
      problem_rows: document.querySelectorAll('#doctor-problems tbody tr').length,
      scrolls_sideways: document.documentElement.scrollWidth > document.documentElement.clientWidth
    };
  }

  function whenDrawn(label, test) {
    return d.waitUntil(label, test, 60000).then(drawnView);
  }

  function wholeView() {
    return document.getElementById('doctor-passes') && document.getElementById('doctor-problems') &&
      document.querySelector('#body-doctor .docproblems');
  }

  // Healthy but for errors of routectl's own; then findings, an item, a model
  // problem and failed capability writes at once.
  d.scenario('doctor-layout', function () {
    var out = {};
    serveStates();
    served.panels = function (panels) {
      calmAttention(panels);
      calmWrites(panels);
      passedOnly(panels);
      panels.models.data.rows.forEach(function (row) { row.state = 'ok'; row.cause_key = null; });
    };
    return whenDrawn('the healthy view', wholeView).then(function (r) {
      out.healthy = r;
      served.panels = oneModelProblem;
      return whenDrawn('the view with everything', function () {
        return document.querySelector('#body-doctor .docfinding') &&
          document.querySelector('#body-doctor .docmodels');
      });
    }).then(function (r) { out.busy = r; return out; });
  });

  // One source at a time reports it is unavailable while the others answer;
  // then nothing answers, with the last figures kept.
  d.scenario('doctor-failed-reads', function () {
    var out = {};
    var calm = function (panels) {
      calmWrites(panels);
      passedOnly(panels);
      oneModelProblem(panels);
    };
    function unavailable(env) {
      return { schema_version: env.schema_version, as_of: env.as_of, unavailable: 'probe_down' };
    }
    function failed(source) {
      return function () {
        return document.querySelector('#body-doctor [data-source="' + source + '"] .unavailable-msg');
      };
    }
    function whole() {
      return wholeView() && itemsIn('body-doctor').length > 0 && document.querySelector('#body-doctor .docmodels') &&
        !document.querySelector('#body-doctor .unavailable-msg');
    }
    serveStates();
    served.panels = calm;
    var step = whenDrawn('the whole view', whole).then(function (r) { out.whole = r; });
    ['attention', 'doctor', 'models', 'problems'].forEach(function (source) {
      step = step.then(function () {
        if (source === 'problems') { served.problems = unavailable; }
        else {
          served.panels = function (panels) { calm(panels); panels[source] = unavailable(panels[source]); };
        }
        return whenDrawn(source + ' unavailable', failed(source));
      }).then(function (r) {
        out[source] = r;
        served.panels = calm;
        served.problems = null;
        return whenDrawn('the whole view after ' + source, whole);
      });
    });
    return step.then(function () {
      served.refused = ['/status', '/status/problems'];
      return whenDrawn('kept figures', function () {
        return document.querySelector('#body-doctor .section--stale[data-source="doctor"]') &&
          document.querySelector('#body-doctor .problems-stale');
      });
    }).then(function (r) { out.stale = r; return out; });
  });

  // Nothing has answered yet, then nothing ever does.
  d.scenario('doctor-first-read-fails', function () {
    var out = {};
    var open = null;
    var gate = new Promise(function (resolve) { open = resolve; });
    var pageFetch = window.fetch;
    window.fetch = function (input, init) {
      return gate.then(function () { return pageFetch(input, init); })
        .then(function () { return new Response('', { status: 503 }); });
    };
    return whenDrawn('the loading form', function () {
      return document.querySelector('#body-doctor .skeleton');
    }).then(function (r) {
      out.loading = r;
      open();
      return whenDrawn('every read failed', function () {
        return ['attention', 'doctor', 'models'].every(function (source) {
          return document.querySelector('#body-doctor [data-source="' + source + '"] .unavailable-msg');
        });
      });
    }).then(function (r) { out.failed = r; window.fetch = pageFetch; return out; });
  });

  // A selection in the lanes row while the lanes, the model problems and the
  // checks all change.
  d.scenario('doctor-row-selection', function () {
    var n = 0;
    serveStates();
    served.panels = function (panels) {
      oneModelProblem(panels);
      calmWrites(panels);
      panels.doctor.data.reachability = [];
      for (var i = 0; i <= n; i++) {
        panels.doctor.data.reachability.push({ state_key: 's' + i, reachability: 'reachable' });
        panels.models.data.rows[i].state = 'breaker_open';
      }
      n = Math.min(n + 1, panels.models.data.rows.length - 1);
    };
    function read() {
      return { lanes: textOrNull('#doctor-row-lanes .docreach-value'),
        models: textOrNull('#doctor-row-models .docmodels-lanes') };
    }
    return d.waitUntil('the rows', function () {
      return document.getElementById('doctor-row-lanes') && document.getElementById('doctor-row-models');
    }).then(function () {
      window.getSelection().selectAllChildren(document.querySelector('#doctor-row-lanes .docreach-label'));
      return d.acrossRounds('/status', 2, read);
    });
  });
})(window.routectlDriver);
