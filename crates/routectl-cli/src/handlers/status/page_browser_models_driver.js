// ---- scenarios: the Models view ------------------------------------------
//
// Test-only snippet for page_browser_models_tests.rs, injected after
// page_browser_driver.js. Inputs a test supplies arrive as
// `window.routectlModels`, set by a snippet ahead of this one:
//   holdLanesQuery    hold the seven-day per-model QUERY past the read
//   attentionDown     answer the attention panel as unavailable
//   recoveredLane     `{subject, minutes}`: add a recovered route item for
//                     that route, cleared that many minutes before as_of
//   spanLanes         `[ms, ...]`: add one problem lane per entry, named
//                     `span-<i>`, whose problem began that long before as_of
//                     and which no cause line covers
//   extraCapabilities `[{capability, verdict}, ...]`: add those resolved
//                     capability cells to every lane
//   fleet             replace the lanes with FLEET (below), each built from
//                     a served row, and answer the seven-day per-model read
//                     with a request for each FLEET_USED nickname
//   fleetDupLane      with `fleet`, serve one fable lane twice
//   fleetBadTransit   with `fleet`, serve one lane more changed responses
//                     than it checked
//   fleetRefusal      with `fleet`, serve the opus `pt` lane one learned
//                     refusal
//   fleetMixed        with `fleet`, add MIXED (below): a six-lane model,
//                     two breakers retrying and three seats logged out,
//                     each lane listed by its own active attention item
(function (d) {
  'use strict';

  var opts = window.routectlModels || {};
  var HOLD_MS = 60000;

  function isLanesQuery(init) {
    if (!init || typeof init.body !== 'string') { return false; }
    var body = JSON.parse(init.body);
    return body.window === 'last7d' && body.group_by === 'model' && !body.bucket;
  }

  d.hold(function (url, init) {
    return (opts.holdLanesQuery && url.pathname === '/status/query' && isLanesQuery(init)) ? HOLD_MS : 0;
  });

  // A copy of the first problem lane per `spanLanes` entry, each its own
  // lane, provider and upstream so it draws as its own model row.
  function addSpanLanes(models) {
    var rows = models.data.rows;
    var model = rows.filter(function (row) { return row.state !== 'ok'; })[0];
    var asOf = Date.parse(models.as_of);
    opts.spanLanes.forEach(function (ms, i) {
      var row = JSON.parse(JSON.stringify(model));
      row.lane = 'span-' + i + '#span-' + i;
      row.provider = 'span-' + i;
      row.upstream = 'span-' + i;
      row.cause_key = null;
      row.since_ms = asOf - ms;
      rows.push(row);
    });
  }

  function addCapabilities(models) {
    models.data.rows.forEach(function (row) {
      opts.extraCapabilities.forEach(function (extra) {
        row.capabilities.push({
          capability: extra.capability,
          verdict: extra.verdict,
          supported: null,
          source: null,
          layer: null,
          action: 'none'
        });
      });
    });
  }

  // The live fleet's shape at a smaller size: `[upstream, provider entry,
  // nickname, state, cause key, checked, changed]` per lane. Five seat
  // entries and a passthrough twin share upstreams; one lane carries a state
  // token this page has no words for.
  var ACCOUNT_CAUSE = 'account_unusable:anthropic#b';
  var ROUTE_CAUSE = 'route_circuit_open:pt';
  var FLEET = [
    ['claude-fable-5-2', 'anthropic-a', 'anthropic-fable', 'ok', null, 8, 8],
    ['claude-fable-5-2', 'anthropic-b', 'anthropic-fable', 'credential_unusable', ACCOUNT_CAUSE, 0, 0],
    ['claude-fable-5-2', 'anthropic-c', 'anthropic-fable', 'rate_limited', null, 0, 0],
    ['claude-fable-5-2', 'anthropic-d', 'anthropic-fable', 'quantum_parked', null, 0, 0],
    ['claude-fable-5-2', 'anthropic-e', 'anthropic-fable', 'ok', null, 2, 1],
    ['claude-fable-5-2', 'pt', 'pt-fable', 'breaker_open', ROUTE_CAUSE, 0, 0],
    ['claude-opus-5-5', 'anthropic-a', 'anthropic-opus', 'ok', null, 3, 1],
    ['claude-opus-5-5', 'anthropic-b', 'anthropic-opus', 'ok', null, 0, 0],
    ['claude-opus-5-5', 'anthropic-c', 'anthropic-opus', 'ok', null, 0, 0],
    ['claude-opus-5-5', 'anthropic-d', 'anthropic-opus', 'ok', null, 0, 0],
    ['claude-opus-5-5', 'pt', 'pt-opus', 'ok', null, 4, 0],
    ['claude-haiku-5-5', 'anthropic-a', 'anthropic-haiku', 'ok', null, 0, 0],
    ['claude-haiku-5-5', 'pt', 'pt-haiku', 'breaker_open', ROUTE_CAUSE, 0, 0],
    ['gpt-5.6-sol', 'codex', 'codex-sol', 'ok', null, 0, 0],
    ['claude-next', 'anthropic-a', 'anthropic-next', 'breaker_retrying', null, 0, 0],
    ['claude-mystery', 'anthropic-a', 'anthropic-mystery', 'quantum_parked', null, 0, 0],
    ['claude-sonnet-5', 'anthropic-a', 'anthropic-sonnet', 'ok', null, 0, 0],
    ['claude-sonnet-5', 'anthropic-b', 'anthropic-sonnet', 'ok', null, 0, 0],
    ['claude-sonnet-5', 'pt', 'pt-sonnet', 'ok', null, 0, 0],
    ['gemini-3-pro', 'gem', 'gem-pro', 'ok', null, 0, 0]
  ];
  var FLEET_USED = ['pt-opus', 'codex-sol'];

  // A six-lane model in mixed states, in FLEET's shape. Each lane that is
  // not ok has a cause of its own, which the attention list carries as an
  // active item: [cause key, kind, subject, cause words].
  var MIXED = [
    ['claude-mixed', 'mixed-a', 'mixed', 'breaker_retrying', 'route_circuit_open:mixed-a', 0, 0],
    ['claude-mixed', 'mixed-b', 'mixed', 'breaker_retrying', 'route_circuit_open:mixed-b', 0, 0],
    ['claude-mixed', 'mixed-c', 'mixed', 'credential_unusable', 'account_unusable:anthropic#mc', 0, 0],
    ['claude-mixed', 'mixed-d', 'mixed', 'credential_unusable', 'account_unusable:anthropic#md', 0, 0],
    ['claude-mixed', 'mixed-e', 'mixed', 'credential_unusable', 'account_unusable:anthropic#me', 0, 0],
    ['claude-mixed', 'mixed-f', 'mixed', 'ok', null, 0, 0]
  ];

  function mixedItem(spec, asOfMs) {
    var isRoute = spec[4].indexOf('route_circuit_open:') === 0;
    return {
      key: spec[4],
      kind: isRoute ? 'route_circuit_open' : 'account_unusable',
      severity: isRoute ? 'degraded' : 'broken',
      state: 'active',
      subject: spec[1],
      account: isRoute ? null : spec[4].slice('account_unusable:'.length),
      cause: isRoute ? 'Circuit open, retrying on the next request' : 'Logged out',
      raw_token: spec[3],
      since_ms: asOfMs,
      until_ms: null,
      recovered_at_ms: null,
      fix: null,
      remediation: null,
      target: 'models',
      targets: null
    };
  }

  // The fleet's one lane on its provider entry's own key.
  var OWN_KEY_ENTRY = 'gem';

  // One fleet lane, every other field as the served `template` row has it.
  function fleetLane(template, spec) {
    var row = JSON.parse(JSON.stringify(template));
    row.upstream = spec[0];
    row.provider = spec[1];
    row.lane = spec[1] + '#' + spec[0];
    row.nicknames = [spec[2]];
    row.state = spec[3];
    row.cause_key = spec[4];
    row.since_ms = null;
    var seat = spec[1].indexOf('anthropic-') === 0 ? spec[1].slice('anthropic-'.length) : null;
    row.account = seat ? 'anthropic#' + seat : (spec[1] === OWN_KEY_ENTRY ? '#' + spec[1] : null);
    row.login_label = seat;
    row.refusals = [];
    row.transit = {
      checked: spec[5],
      changed: spec[6],
      top_paths: spec[6] > 0 ? [{ path: '/usage/speed', count: spec[6] }] : []
    };
    return row;
  }

  // Once a scenario sets `fleetMoved`, every later answer serves this lane
  // as credential_unusable.
  var MOVED_LANE = 'anthropic-b#claude-opus-5-5';
  var REFUSAL_LANE = 'pt#claude-opus-5-5';
  var fleetMoved = false;

  // The fleet's lanes, with the changes a scenario asks for.
  function useFleet(models) {
    var template = models.data.rows[0];
    var rows = FLEET.map(function (spec) { return fleetLane(template, spec); });
    if (opts.fleetDupLane) { rows.push(JSON.parse(JSON.stringify(rows[0]))); }
    if (opts.fleetBadTransit) { rows[6].transit.changed = rows[6].transit.checked + 1; }
    if (opts.fleetRefusal) {
      rows.forEach(function (row) {
        if (row.lane === REFUSAL_LANE) {
          row.refusals = [{ capability: 'web_search', verdict: 'broken', action: 'strip', value: null }];
        }
      });
    }
    rows.forEach(function (row) {
      if (fleetMoved && row.lane === MOVED_LANE) { row.state = 'credential_unusable'; }
    });
    if (opts.fleetMixed) {
      rows = rows.concat(MIXED.map(function (spec) { return fleetLane(template, spec); }));
    }
    models.data.rows = rows;
  }

  function addMixedItems(attention) {
    var asOf = Date.parse(attention.as_of);
    MIXED.forEach(function (spec) {
      if (spec[4]) { attention.data.items.push(mixedItem(spec, asOf)); }
    });
  }

  // The seven-day per-model read, answering a request for each used
  // nickname besides what it read.
  function fleetQuery(text) {
    var body = JSON.parse(text);
    if (!body.data || !Array.isArray(body.data.groups) || !body.data.groups.length) { return text; }
    var seen = body.data.groups[0];
    FLEET_USED.forEach(function (label) {
      var g = JSON.parse(JSON.stringify(seen));
      g.label = label;
      body.data.groups.push(g);
    });
    return JSON.stringify(body);
  }

  d.rewrite(function (url, text) {
    if (opts.fleet && url.pathname === '/status/query') { return fleetQuery(text); }
    if (url.pathname !== '/status' ||
        !(opts.attentionDown || opts.recoveredLane || opts.spanLanes || opts.extraCapabilities ||
          opts.fleet)) {
      return text;
    }
    var agg = JSON.parse(text);
    if (opts.fleet) { useFleet(agg.panels.models); }
    if (opts.spanLanes) { addSpanLanes(agg.panels.models); }
    if (opts.extraCapabilities) { addCapabilities(agg.panels.models); }
    var attention = agg.panels.attention;
    if (opts.fleet && opts.fleetMixed) { addMixedItems(attention); }
    if (opts.attentionDown) {
      agg.panels.attention = {
        schema_version: attention.schema_version,
        as_of: attention.as_of,
        unavailable: 'probe_down',
        data: null
      };
    }
    if (opts.recoveredLane) {
      var at = Date.parse(agg.panels.models.as_of) - opts.recoveredLane.minutes * 60000;
      attention.data.items.push({
        key: 'route_circuit_open:' + opts.recoveredLane.subject,
        kind: 'route_circuit_open',
        severity: 'degraded',
        state: 'recovered',
        subject: opts.recoveredLane.subject,
        account: null,
        cause: 'Circuit open',
        raw_token: 'breaker_open',
        since_ms: null,
        until_ms: null,
        recovered_at_ms: at,
        fix: null,
        remediation: null,
        target: 'models',
        targets: null
      });
    }
    return JSON.stringify(agg);
  });

  function textIn(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  // One lane block of an opened model: its provider label, its own panel's
  // id, its state, and the labels of its pairs and lists.
  function laneOf(block) {
    var label = block.querySelector(':scope > .dpanel-label');
    var panel = block.querySelector(':scope > .dpanel-body > .dpanel');
    var pairs = {};
    Array.prototype.forEach.call(panel.querySelectorAll(':scope > .deflist > .def'), function (def) {
      pairs[def.querySelector('dt').textContent] = d.shownText(def.querySelector('dd'));
    });
    return {
      label: label ? label.textContent : null,
      id: panel.id,
      pairs: pairs,
      names: Array.prototype.map.call(panel.querySelectorAll('.models-link'), function (a) {
        return a.textContent;
      }),
      lists: Array.prototype.map.call(
        panel.querySelectorAll(':scope > .dpanel-block > .dpanel-label'), function (n) {
          return n.textContent;
        })
    };
  }

  // Every model row and cause line of the view, in document order.
  function rows() {
    var body = document.getElementById('body-models');
    var out = [];
    Array.prototype.forEach.call(body.querySelectorAll('tbody > tr'), function (tr) {
      var table = tr.closest('table').id;
      if (tr.classList.contains('models-cause-row')) {
        out.push({ kind: 'cause', table: table, id: tr.id, text: textIn(tr, '.models-cause-text'),
          subject: textIn(tr, '.models-cause-subject'),
          lead: tr.querySelector('.models-cause').firstElementChild.className,
          count: textIn(tr, '.models-cause-count'), fix: textIn(tr, '.models-cause-fix') });
        return;
      }
      if (!tr.classList.contains('exp-row')) { return; }
      var cells = tr.children;
      var detail = document.getElementById(tr.id + '-detail');
      out.push({
        kind: 'model',
        table: table,
        id: tr.id,
        upstream: textIn(cells[2], '.models-upstream'),
        names: Array.prototype.map.call(cells[2].querySelectorAll('.models-link'), function (a) {
          return { text: a.textContent, href: a.getAttribute('href') };
        }),
        lane_count: cells[3].textContent,
        state: d.shownText(cells[1]),
        state_lines: Array.prototype.map.call(cells[1].querySelectorAll('.models-state'), function (n) {
          return d.shownText(n);
        }),
        refuses: d.shownText(cells[4]),
        refuses_name: d.accessibleName(cells[4]),
        transit: d.shownText(cells[5]),
        transit_name: d.accessibleName(cells[5]),
        toggle_name: document.getElementById(tr.id + '-toggle').getAttribute('aria-label'),
        lanes: Array.prototype.map.call(detail.querySelectorAll('.models-lane'), laneOf)
      });
    });
    return out;
  }

  // The main table's column headers, the row toggle's first.
  function headers() {
    return Array.prototype.map.call(document.querySelectorAll('#models-lanes thead th'), function (th) {
      return th.textContent;
    });
  }

  // The card the main table sits in: its title, and whether the collapsed
  // lanes sit in it too.
  function cardOf() {
    var card = document.getElementById('models-lanes').closest('.card');
    var unused = document.getElementById('models-unused');
    return card ? {
      title: textIn(card, '.card-title'),
      holds_unused: !!unused && card.contains(unused)
    } : null;
  }

  function cardHint() {
    var card = document.getElementById('models-lanes').closest('.card');
    return card ? textIn(card, ':scope > .card-head .card-hint') : null;
  }

  // Every refusal and capability row, open or not, with its tooltip.
  function caps(body) {
    return Array.prototype.map.call(body.querySelectorAll('.models-cap'), function (row) {
      return {
        name: textIn(row, '.models-cap-name'),
        verdict: textIn(row, '.models-cap-verdict'),
        title: row.title,
        unsupported: row.classList.contains('models-cap--unsupported')
      };
    });
  }

  // A nickname link's computed weight and underline at rest, then with
  // keyboard focus.
  function linkLook() {
    var link = document.querySelector('#models-lanes tr.exp-row .models-link');
    if (!link) { throw new Error('no nickname link in the lane table'); }
    var rest = getComputedStyle(link);
    var out = { weight: rest.fontWeight, decoration: rest.textDecorationLine };
    link.focus();
    var focused = getComputedStyle(link);
    out.focus_visible = link.matches(':focus-visible');
    out.focus_decoration = focused.textDecorationLine;
    out.focus_outline = focused.outlineStyle + ' ' + focused.outlineWidth;
    link.blur();
    var cell = link.closest('th');
    out.cell_weight = cell ? getComputedStyle(cell).fontWeight : null;
    return out;
  }

  function seen() {
    var body = document.getElementById('body-models');
    var unused = document.getElementById('models-unused');
    return {
      headers: headers(),
      card: cardOf(),
      hint: cardHint(),
      caps: caps(body),
      chips: body.querySelectorAll('.hchip').length,
      rows: rows(),
      unused: unused ? textIn(unused, 'summary') : null,
      error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length,
      transit_nodes: Array.prototype.map.call(body.querySelectorAll('.models-transit'), function (n) {
        return d.accessibleName(n);
      }),
      detail_texts: Array.prototype.map.call(body.querySelectorAll('.detail-row'), function (n) {
        return n.textContent;
      })
    };
  }

  // ---- capability rows ---------------------------------------------------

  // Every opened lane's capabilities block and changed-fields block, by its
  // lane panel's id: each row's cells' edges and text, the chips inside, and
  // how many capabilities blocks the lane panel holds.
  function listRows(block, rowSel, nameSel, valueSel) {
    if (!block) { return null; }
    return Array.prototype.map.call(block.querySelectorAll(rowSel), function (row) {
      var name = row.querySelector(nameSel);
      var value = row.querySelector(valueSel);
      return {
        name: name.textContent,
        value: value.textContent,
        title: row.title,
        name_box: box(name),
        value_box: box(value),
        row_box: box(row),
        font: getComputedStyle(name).fontFamily + ' ' + getComputedStyle(name).fontSize,
        font_family: getComputedStyle(name).fontFamily,
        font_size: getComputedStyle(name).fontSize
      };
    });
  }

  function laneLists(panel) {
    var out = { id: panel.id, cap_blocks: 0, caps: null, paths: null, chips: 0, commas: 0 };
    Array.prototype.forEach.call(panel.querySelectorAll(':scope > .dpanel-block'), function (b) {
      var label = b.querySelector(':scope > .dpanel-label').textContent;
      var body = b.querySelector(':scope > .dpanel-body');
      if (label === 'Capabilities') {
        out.cap_blocks += 1;
        out.caps = listRows(body, '.models-cap', '.models-cap-name', '.models-cap-verdict');
        out.chips = body.querySelectorAll('.hchip, .hchips').length;
        out.commas = (body.textContent.match(/,/g) || []).length;
      } else if (label === 'Changed fields') {
        out.paths = listRows(body, '.models-path', '.models-path-name', '.models-path-count');
      }
    });
    return out;
  }

  d.scenario('models-caps', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        var fold = document.getElementById('models-unused');
        if (fold) { fold.open = true; }
        Array.prototype.forEach.call(document.querySelectorAll('#body-models tr.exp-row'), function (tr) {
          document.getElementById(tr.id + '-toggle').click();
        });
        return d.sleep(300);
      })
      .then(function () {
        var lanes = document.querySelectorAll('#body-models .models-lane > .dpanel-body > .dpanel');
        return { lanes: Array.prototype.map.call(lanes, laneLists) };
      });
  });

  // ---- every opened lane shares one panel layout --------------------------

  function box(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width };
  }

  function headerBoxes(tableId) {
    var table = document.getElementById(tableId);
    if (!table) { return null; }
    return Array.prototype.map.call(table.querySelectorAll('thead th'), function (th) {
      return { text: th.textContent, left: th.getBoundingClientRect().left,
        width: th.getBoundingClientRect().width };
    });
  }

  function blockBoxes(b) {
    var label = b.querySelector(':scope > .dpanel-label');
    return {
      label: label ? label.textContent : null,
      label_box: label ? box(label) : null,
      body_box: box(b.querySelector(':scope > .dpanel-body'))
    };
  }

  // Each lane block of an opened model, with where its own pairs' keys and
  // its own lists draw.
  function panelLanes(detail) {
    return Array.prototype.map.call(detail.querySelectorAll('.models-lane'), function (lane) {
      var inner = lane.querySelector(':scope > .dpanel-body > .dpanel');
      var out = blockBoxes(lane);
      out.blocks = Array.prototype.map.call(inner.querySelectorAll(':scope > .dpanel-block'), blockBoxes);
      out.keys = Array.prototype.map.call(inner.querySelectorAll(':scope > .deflist dt'), box);
      return out;
    });
  }

  // Opens the fold, then every lane row of both tables, and reads where each
  // panel draws its blocks and where each table draws its columns.
  d.scenario('models-panels', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        var fold = document.getElementById('models-unused');
        if (fold) { fold.open = true; }
        var rows = document.querySelectorAll('#body-models tr.exp-row');
        if (!rows.length) { throw new Error('no model row drawn'); }
        Array.prototype.forEach.call(rows, function (tr) {
          document.getElementById(tr.id + '-toggle').click();
        });
        return d.waitUntil('every lane panel open', function () {
          return Array.prototype.every.call(rows, function (tr) {
            return !document.getElementById(tr.id + '-detail').hidden;
          });
        }).then(function () { return rows; });
      })
      .then(function (rows) {
        var wrap = document.getElementById('models-lanes-wrap');
        return {
          inner_width: window.innerWidth,
          root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
          page_scrolls_sideways: document.documentElement.scrollWidth > window.innerWidth,
          wrap_client_right: wrap.getBoundingClientRect().left + wrap.clientWidth,
          headers: { lanes: headerBoxes('models-lanes'), unused: headerBoxes('models-unused-models') },
          panels: Array.prototype.map.call(rows, function (tr) {
            var detail = document.getElementById(tr.id + '-detail');
            var panel = detail.querySelector('.dpanel');
            return {
              id: tr.id,
              table: tr.closest('table').id,
              panel_box: panel ? box(panel) : null,
              lanes: panelLanes(detail)
            };
          })
        };
      });
  });

  // ---- no word breaks inside itself ----------------------------------------

  // Where `el`'s text moves to a new line between two characters neither of
  // which is a space, unless the first is one of `after`: each character's
  // line is the top of its own box.
  function midWordBreaks(el, after) {
    var found = [];
    var walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    var prev = null;
    var node;
    while ((node = walker.nextNode())) {
      for (var i = 0; i < node.data.length; i += 1) {
        var range = document.createRange();
        range.setStart(node, i);
        range.setEnd(node, i + 1);
        var rects = range.getClientRects();
        if (!rects.length) { continue; }
        var ch = node.data.charAt(i);
        if (prev && rects[0].top - prev.top > rects[0].height / 2 &&
            !/\s/.test(prev.ch) && !/\s/.test(ch) && after.indexOf(prev.ch) < 0) {
          found.push(el.textContent.slice(0, i) + '|' + el.textContent.slice(i));
        }
        prev = { top: rects[0].top, ch: ch };
      }
    }
    return found;
  }

  // Each kind of word, and the characters a line may break after inside it.
  var WORD_KINDS = {
    capability: { selector: '.models-cap-name', after: '' },
    verdict: { selector: '.models-cap-verdict', after: '' },
    model: { selector: '.models-upstream', after: '.:' },
    nickname: { selector: '.models-title .models-link', after: '' },
    path: { selector: '.models-path-name', after: '_' + String.fromCharCode(47) }
  };

  // A Models table's scroller: how wide its content is against what it
  // shows, and how it treats what does not fit.
  function scroller(id) {
    var wrap = document.getElementById(id);
    return wrap ? {
      scroll_width: wrap.scrollWidth,
      client_width: wrap.clientWidth,
      overflow_x: getComputedStyle(wrap).overflowX
    } : null;
  }

  // The longest model id drawn in the lane table or the fold, with its right
  // edge measured from the start of its scroller's content.
  function longestModelId() {
    var best = null;
    Array.prototype.forEach.call(document.querySelectorAll('#body-models .models-upstream'),
      function (n) {
        if (best && best.text.length >= n.textContent.length) { return; }
        var wrap = n.closest('.tablewrap');
        best = {
          text: n.textContent,
          right_in_scroller: n.getBoundingClientRect().right -
            wrap.getBoundingClientRect().left + wrap.scrollLeft,
          scroller_scroll_width: wrap.scrollWidth
        };
      });
    return best;
  }

  // Opens the fold and every model row, then reads, per kind of word, how
  // many elements were drawn and every one split across lines mid-word;
  // and each table's scroller with every model open.
  d.scenario('models-words', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        var fold = document.getElementById('models-unused');
        if (fold) { fold.open = true; }
        var rows = document.querySelectorAll('#body-models tr.exp-row');
        Array.prototype.forEach.call(rows, function (tr) {
          document.getElementById(tr.id + '-toggle').click();
        });
        return d.waitUntil('every model open', function () {
          return Array.prototype.every.call(rows, function (tr) {
            return !document.getElementById(tr.id + '-detail').hidden;
          });
        });
      })
      .then(function () {
        var kinds = {};
        Object.keys(WORD_KINDS).forEach(function (kind) {
          var nodes = document.querySelectorAll('#body-models ' + WORD_KINDS[kind].selector);
          var broken = [];
          Array.prototype.forEach.call(nodes, function (n) {
            broken = broken.concat(midWordBreaks(n, WORD_KINDS[kind].after));
          });
          kinds[kind] = { drawn: nodes.length, broken: broken };
        });
        var refuses = document.querySelectorAll('#models-lanes tr.exp-row .models-caps');
        return {
          inner_width: window.innerWidth,
          root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
          page_scrolls_sideways:
            document.documentElement.scrollWidth > document.documentElement.clientWidth,
          closed_refuses_lists: refuses.length,
          kinds: kinds,
          lanes_scroller: scroller('models-lanes-wrap'),
          unused_scroller: scroller('models-unused-models-wrap'),
          longest_id: longestModelId()
        };
      });
  });

  function lanesDrawn() {
    var body = document.getElementById('body-models');
    return !!document.getElementById('models-lanes') && !body.querySelector('.skeleton');
  }

  function lanesQueryAnswered() {
    return d.waitUntil('the per-model QUERY answer', function () {
      return window.routectlModelsAnswered;
    });
  }

  // The page's own fetch marks when an answer to the per-model QUERY has
  // been handed over, so a scenario reads the view after it applied. Once a
  // scenario sets `failLanes`, every per-model QUERY answers 503 instead.
  var pageFetch = window.fetch;
  var failLanes = false;
  var lanesFailed = 0;
  window.fetch = function (input, init) {
    var lanes = isLanesQuery(init);
    if (lanes && failLanes) {
      return Promise.resolve(new Response('', { status: 503 })).then(function (resp) {
        setTimeout(function () { lanesFailed += 1; }, 0);
        return resp;
      });
    }
    return pageFetch(input, init).then(function (resp) {
      if (lanes) { setTimeout(function () { window.routectlModelsAnswered = true; }, 0); }
      return resp;
    });
  };

  // The computed color `color: var(--faint)` resolves to in the page's theme.
  function faintColor() {
    var probe = document.createElement('span');
    probe.style.color = 'var(--faint)';
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }

  function edges(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, width: r.width };
  }

  // Where the main table's last two columns sit against the scroller that
  // shows the card's content, and how each absent value draws.
  function reach() {
    var wrap = document.getElementById('models-lanes-wrap');
    var ths = document.querySelectorAll('#models-lanes thead th');
    var refuses = ths[4];
    var transit = ths[5];
    var absent = document.querySelectorAll('#models-lanes tr.exp-row .models-absent');
    return {
      inner_width: window.innerWidth,
      wrap: edges(wrap),
      wrap_scroll: wrap.scrollWidth,
      wrap_client: wrap.clientWidth,
      refuses_header: refuses.textContent,
      refuses: edges(refuses),
      transit_header: transit.textContent,
      transit: edges(transit),
      transit_cells: Array.prototype.map.call(
        document.querySelectorAll('#models-lanes tr.exp-row'), function (tr) {
          return edges(tr.children[5]);
        }),
      faint: faintColor(),
      absent_colors: Array.prototype.map.call(absent, function (n) {
        return getComputedStyle(n).color;
      })
    };
  }

  d.scenario('models-reach', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(reach);
  });

  d.scenario('models-rows', function () {
    var ready = d.waitUntil('the lane table', lanesDrawn);
    var settled = opts.holdLanesQuery
      ? ready.then(function () { return d.sleep(3000); })
      : ready.then(lanesQueryAnswered).then(function () { return d.sleep(300); });
    return settled.then(seen);
  });

  d.scenario('models-link-look', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(linkLook);
  });

  // A model row expanded, then two changed rounds of one lane's transit
  // count.
  d.scenario('models-kept', function () {
    var lane = 'anthropic#claude-sonnet-4-5';
    d.rewrite(function (url, text, n) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      agg.panels.models.data.rows.forEach(function (row) {
        if (row.lane === lane) { row.transit.checked += n; }
      });
      return JSON.stringify(agg);
    });
    var node = null;
    return d.waitUntil('the lane table', lanesDrawn).then(function () {
      node = Array.prototype.filter.call(document.querySelectorAll('#models-lanes tr.exp-row'), function (tr) {
        return textIn(tr, '.models-upstream') === 'claude-sonnet-4-5';
      })[0];
      if (!node) { throw new Error('no sonnet model row'); }
      document.getElementById(node.id + '-toggle').click();
      return d.acrossRounds('/status', 2, function () {
        var live = document.getElementById(node.id);
        var detail = document.getElementById(node.id + '-detail');
        return {
          same_node: live === node,
          connected: node.isConnected,
          open: !!detail && !detail.hidden,
          detail: detail ? detail.textContent : null,
          figure: live ? live.children[5].textContent : null
        };
      });
    });
  });

  // An unused lane expanded inside its open collapsed line, then every
  // later per-model QUERY failing: the collapsed line and the row are read
  // once the first failure applied and again after the next round.
  d.scenario('models-stale-fold', function () {
    var fold = null;
    var node = null;
    function observe() {
      var live = node && document.getElementById(node.id);
      var detail = node && document.getElementById(node.id + '-detail');
      var nowFold = document.getElementById('models-unused');
      return {
        failed: lanesFailed,
        unused: nowFold ? textIn(nowFold, 'summary') : null,
        same_fold: !!fold && nowFold === fold,
        fold_open: !!nowFold && nowFold.open,
        same_node: !!node && live === node,
        connected: !!node && node.isConnected,
        in_fold: !!node && !!fold && fold.contains(node),
        open: !!detail && !detail.hidden
      };
    }
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered).then(function () {
      return d.waitUntil('the collapsed lanes', function () {
        return document.querySelector('#models-unused-models tr.exp-row');
      });
    }).then(function (row) {
      fold = document.getElementById('models-unused');
      fold.open = true;
      node = row;
      document.getElementById(node.id + '-toggle').click();
      var before = observe();
      failLanes = true;
      return d.waitUntil('a failed per-model QUERY', function () { return lanesFailed > 0; })
        .then(function () { return d.sleep(300); })
        .then(function () {
          var failedOnce = observe();
          return d.waitFor('/status', 1).then(function () {
            return { before: before, failed_once: failedOnce, next_round: observe() };
          });
        });
    });
  });

  function focusedId() {
    var node = document.activeElement;
    return node === document.body ? 'body' : (node.id || node.tagName.toLowerCase());
  }

  // Follow a nickname's link from the keyboard (focused, then activated:
  // the click a keyboard Enter on a link dispatches) and read Traffic once
  // its QUERY answered, then again after the next refresh.
  d.scenario('models-link', function () {
    var href = null;
    var out = {};
    var link = null;
    return d.waitUntil('the lane table', lanesDrawn).then(function () {
      link = Array.prototype.filter.call(document.querySelectorAll('#models-lanes .models-link'), function (a) {
        return a.textContent === 'sonnet';
      })[0];
      if (!link) { throw new Error('no sonnet link'); }
      var detail = link.closest('tr.detail-row');
      if (detail && detail.hidden) {
        document.getElementById(detail.id.replace(/-detail$/, '') + '-toggle').click();
      }
      return d.waitUntil('the sonnet link shown', function () { return link.getClientRects().length > 0; });
    }).then(function () {
      href = link.getAttribute('href');
      link.focus();
      out.focused_before = focusedId();
      link.click();
      return d.waitUntil('the Traffic table', function () {
        var tab = document.querySelector('#tabbar [aria-selected="true"]');
        return tab && tab.getAttribute('data-tab') === 'traffic' &&
          document.getElementById('traffic-groups');
      });
    }).then(function () {
      return d.sleep(500);
    }).then(function () {
      var strip = document.querySelector('#body-traffic .card-title');
      out.href = href;
      out.hash = location.hash;
      out.strip = strip ? strip.textContent : null;
      out.focused = focusedId();
      out.focused_text = document.activeElement.textContent;
      var heading = document.activeElement;
      return d.waitFor('/status/query', 1).then(function () {
        out.focused_after_refresh = focusedId();
        out.same_heading = document.activeElement === heading && heading.isConnected;
        return out;
      });
    });
  });

  // Every nickname link's address as drawn, read once the lanes drew.
  d.scenario('models-link-hrefs', function () {
    return d.waitUntil('the lane table', lanesDrawn).then(function () {
      return {
        hrefs: Array.prototype.map.call(document.querySelectorAll('#body-models .models-link'), function (a) {
          return a.getAttribute('href');
        })
      };
    });
  });

  // Open Traffic scoped from the address, then switch to Models and read
  // the address once the per-model QUERY answered.
  d.scenario('models-scope-then-lanes', function () {
    return d.waitUntil('the Traffic table', function () {
      return document.getElementById('traffic-groups');
    }).then(function () {
      document.getElementById('tab-models').click();
      return lanesQueryAnswered();
    }).then(function () {
      return { models_hash: location.hash };
    });
  });
  // ---- the fleet: one row per model ------------------------------------

  // Every model row of both tables opened, the fold opened, then the Models
  // badge and Doctor's model-problem line.
  d.scenario('models-fleet', function () {
    var out = null;
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        var fold = document.getElementById('models-unused');
        if (fold) { fold.open = true; }
        Array.prototype.forEach.call(document.querySelectorAll('#body-models tr.exp-row'), function (tr) {
          document.getElementById(tr.id + '-toggle').click();
        });
        return d.sleep(300);
      })
      .then(function () {
        out = seen();
        var badge = document.getElementById('badge-models');
        out.models_badge = badge.hidden ? null : badge.textContent;
        out.detail_ids = Array.prototype.map.call(
          document.querySelectorAll('#body-models .detail-row [id]'), function (n) { return n.id; });
        document.getElementById('tab-doctor').click();
        return d.waitUntil('the doctor model-problem count', function () {
          return document.querySelector('#body-doctor .docmodels-count');
        });
      })
      .then(function () {
        out.doctor_count = document.querySelector('#body-doctor .docmodels-count').textContent;
        out.doctor_lanes = textIn(document, '#body-doctor .docmodels-lanes');
        return out;
      });
  });

  // The opus row opened, then one of its seats served as
  // credential_unusable from the next answer on, read across two refreshes.
  d.scenario('models-fleet-moves', function () {
    var node = null;
    function modelIds() {
      return Array.prototype.map.call(document.querySelectorAll('#models-lanes tr.exp-row'), function (tr) {
        return tr.id;
      });
    }
    function observe() {
      var live = document.getElementById(node.id);
      var detail = document.getElementById(node.id + '-detail');
      return {
        same_node: live === node,
        connected: node.isConnected,
        open: !!detail && !detail.hidden,
        index: modelIds().indexOf(node.id),
        order: modelIds(),
        state: live ? d.shownText(live.children[1]) : null
      };
    }
    return d.waitUntil('the lane table', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        node = Array.prototype.filter.call(document.querySelectorAll('#models-lanes tr.exp-row'), function (tr) {
          return textIn(tr, '.models-upstream') === 'claude-opus-5-5';
        })[0];
        if (!node) { throw new Error('no opus model row'); }
        document.getElementById(node.id + '-toggle').click();
        var rounds = d.acrossRounds('/status', 2, observe);
        fleetMoved = true;
        return rounds;
      });
  });

  // The section once it drew its card or its table.
  d.scenario('models-fault', function () {
    return d.waitUntil('the section drawn', function () {
      var body = document.getElementById('body-models');
      return !body.querySelector('.skeleton') &&
        (body.querySelector('.unavailable-msg') || document.getElementById('models-lanes'));
    }).then(function () {
      var body = document.getElementById('body-models');
      return {
        error_cards: body.querySelectorAll('.unavailable-msg').length,
        tables: body.querySelectorAll('table').length
      };
    });
  });
})(window.routectlDriver);
