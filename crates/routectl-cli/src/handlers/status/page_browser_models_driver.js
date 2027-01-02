// ---- scenarios: the Models view ------------------------------------------
//
// Test-only snippet for page_browser_models_tests.rs, injected after
// page_browser_driver.js. Inputs a test supplies arrive as
// `window.routectlModels`, set by a snippet ahead of this one:
//   holdLanesQuery    hold the seven-day per-model QUERY until the page's
//                     own timeout fails it
//   lanesHoldMs       hold the seven-day per-model QUERY that long, then
//                     let it answer
//   attentionDown     answer the attention panel as unavailable
//   recoveredLane     `{subject, minutes}`: add a recovered route item for
//                     that route, cleared that many minutes before as_of
//   spanLanes         `[ms, ...]`: add one problem lane per entry, named
//                     `span-<i>`, whose problem began that long before as_of
//                     and which no cause line covers
//   extraCapabilities `[{capability, verdict, ...}, ...]`: add those
//                     resolved capability cells to every lane; `supported`,
//                     `layer`, `evidence`, `action` and `refusal_effect` are
//                     copied when given
//   builtRounds       `[[row, ...], ...]`: serve the models panel's rows as
//                     a test built them, the first entry until a scenario
//                     moves `builtRound` on
//   learningRounds    `[flag, ...]`: with `builtRounds`, serve the models
//                     panel's `learning_enabled` as that round's entry, or
//                     leave the field out where it is null
//   evidenceModel     the upstream the evidence scenarios pick
//   firstPane         the upstream whose pane `models-restrictions` reads
//                     before it picks the evidence model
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
//   fleetTwoNames     with `fleet`, serve the opus `pt` lane a second
//                     nickname
//   noCapabilities    serve every lane with no capability cell
//   survivor          the upstream `models-survive` picks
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
    if (url.pathname !== '/status/query' || !isLanesQuery(init)) { return 0; }
    if (opts.holdLanesQuery) { return HOLD_MS; }
    return opts.lanesHoldMs || 0;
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
        var cell = {
          capability: extra.capability,
          verdict: extra.verdict,
          supported: null,
          source: null,
          layer: null,
          action: 'none'
        };
        ['supported', 'layer', 'evidence', 'action', 'refusal_effect'].forEach(function (k) {
          if (k in extra) { cell[k] = extra[k]; }
        });
        row.capabilities.push(cell);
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

  // A learned refusal of `capability` as the panel builds one: from the
  // lane's capability cell, which the learned tier decides as unsupported.
  function plantRefusal(row, capability) {
    var cell = row.capabilities.filter(function (c) { return c.capability === capability; })[0];
    if (!cell) { throw new Error('the lane has no ' + capability + ' cell to refuse'); }
    cell.verdict = 'broken';
    cell.supported = false;
    cell.layer = 'learned';
    cell.action = 'strip';
    row.refusals = [{ capability: capability, verdict: 'broken', action: 'strip', value: null }];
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
        if (row.lane === REFUSAL_LANE) { plantRefusal(row, 'web_search'); }
      });
    }
    rows.forEach(function (row) {
      if (fleetMoved && row.lane === MOVED_LANE) { row.state = 'credential_unusable'; }
      if (opts.fleetTwoNames && row.lane === REFUSAL_LANE) { row.nicknames.push('pt-opus-fast'); }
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

  function serveLearning(data, flag) {
    if (flag === null) { delete data.learning_enabled; } else { data.learning_enabled = flag; }
  }

  // The upstreams a scenario has taken out of every later answer.
  var dropped = [];

  // Which of `builtRounds` the answers serve.
  var builtRound = 0;

  d.rewrite(function (url, text) {
    if (opts.fleet && url.pathname === '/status/query') { return fleetQuery(text); }
    if (url.pathname !== '/status' ||
        !(opts.attentionDown || opts.recoveredLane || opts.spanLanes || opts.extraCapabilities ||
          opts.fleet || opts.noCapabilities || opts.builtRounds || dropped.length)) {
      return text;
    }
    var agg = JSON.parse(text);
    if (opts.builtRounds) {
      agg.panels.models.data.rows = JSON.parse(JSON.stringify(opts.builtRounds[builtRound]));
      if (opts.learningRounds) { serveLearning(agg.panels.models.data, opts.learningRounds[builtRound]); }
    }
    if (opts.fleet) { useFleet(agg.panels.models); }
    if (opts.spanLanes) { addSpanLanes(agg.panels.models); }
    if (opts.extraCapabilities) { addCapabilities(agg.panels.models); }
    if (opts.noCapabilities) {
      agg.panels.models.data.rows.forEach(function (row) { row.capabilities = []; });
    }
    dropped.forEach(function (upstream) {
      agg.panels.models.data.rows = agg.panels.models.data.rows.filter(function (row) {
        return row.upstream !== upstream;
      });
    });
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

  var LIST = 'models-lanes';
  var PANE = 'models-lanes-detail';

  function textIn(node, selector) {
    var found = node.querySelector(selector);
    return found ? found.textContent : null;
  }

  function box(node) {
    var r = node.getBoundingClientRect();
    return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width };
  }

  function lanesDrawn() {
    var body = document.getElementById('body-models');
    return !!document.getElementById(LIST) && !body.querySelector('.skeleton');
  }

  function lanesQueryAnswered() {
    return d.waitUntil('the per-model QUERY answer', function () {
      return window.routectlModelsAnswered;
    });
  }

  // The tab's pane slides in as it opens, and headless Chrome may still hold
  // it mid-slide after the sleep, so the slide is ended here.
  function settled() {
    return d.waitUntil('the model list', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); })
      .then(function () {
        document.getElementById(LIST).closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
      });
  }

  function itemButtons() {
    return Array.prototype.slice.call(document.querySelectorAll('#' + LIST + ' .lp-item'));
  }

  function itemOf(upstream) {
    return itemButtons().filter(function (b) { return textIn(b, '.models-upstream') === upstream; })[0];
  }

  // Pick `upstream` as a pointer would, and wait for its pane.
  function pick(upstream) {
    var btn = itemOf(upstream);
    if (!btn) { throw new Error('no item for ' + upstream); }
    btn.click();
    return d.waitUntil(upstream + ' in the pane', function () {
      return paneUpstream() === upstream;
    });
  }

  function paneUpstream() {
    var title = document.getElementById(PANE + '-title');
    return title ? title.textContent : null;
  }

  function laneRows(block) {
    return Array.prototype.slice.call(block.querySelectorAll(':scope > .models-lane-rows > .models-row'));
  }

  // One lane block of the pane: its entry name, its id, its named rows and
  // group headings (name -> the value as shown), the order of its rows'
  // names, and its nickname links.
  function laneOf(block) {
    var label = block.querySelector(':scope > .models-lane-head');
    var pairs = {};
    var heads = [];
    var order = [];
    var groups = {};
    var head = null;
    laneRows(block).forEach(function (row) {
      var name = row.querySelector(':scope > .models-row-name').textContent;
      var value = d.shownText(row.querySelector(':scope > .models-row-value'));
      order.push(name);
      if (row.classList.contains('models-row--head')) {
        heads.push(name);
        head = name;
        groups[head] = [];
      } else if (row.classList.contains('models-cap') || row.classList.contains('models-path')) {
        groups[head].push(name + ' ' + value);
        return;
      } else if (row.classList.contains('models-unseen')) {
        groups[head].push(name);
        return;
      }
      if (name !== '' && !(name in pairs)) { pairs[name] = value; }
    });
    return {
      label: label ? label.textContent : null,
      id: block.id,
      pairs: pairs,
      heads: heads,
      order: order,
      groups: groups,
      names: Array.prototype.map.call(block.querySelectorAll('.models-link'), function (a) {
        return a.textContent;
      })
    };
  }

  // The pane as drawn now: which model, its lane blocks, its text and ids.
  function paneOf() {
    var pane = document.getElementById(PANE);
    if (!pane) { return null; }
    return {
      upstream: paneUpstream(),
      text: pane.textContent,
      lanes: Array.prototype.map.call(pane.querySelectorAll('.models-lane'), laneOf),
      ids: Array.prototype.map.call(pane.querySelectorAll('[id]'), function (n) { return n.id; }),
      caps: caps(pane)
    };
  }

  // A copyable element as drawn: its tag, focus order and copy marker.
  function codeOf(node) {
    if (!node) { return null; }
    return { tag: node.tagName.toLowerCase(), tab_index: node.tabIndex,
      copy: node.hasAttribute('data-copy') };
  }

  // A cause line's command as the page shows it: innerText follows the
  // element's computed white-space, so a collapsed run of spaces reads
  // collapsed here too.
  function fixShownOf(node) {
    if (!node) { return null; }
    return { text: node.innerText, white_space: getComputedStyle(node).whiteSpace };
  }

  // A cause line's correction in words: its label and text, how many code or
  // copy elements it holds, and whether it stays inside the cause box.
  function remediationOf(cause) {
    var node = cause.querySelector('.models-cause-remediation');
    if (!node) { return null; }
    var outer = box(cause);
    var inner = box(node);
    return {
      label: textIn(node, '.models-cause-label'),
      text: textIn(node, '.models-cause-remediation-text'),
      codes: node.querySelectorAll('code, [data-copy]').length,
      inside: inner.left >= outer.left - 1 && inner.right <= outer.right + 1,
      overflows: cause.scrollWidth > cause.clientWidth + 1 || node.scrollWidth > node.clientWidth + 1
    };
  }

  // Every entry of the list, in document order: a cause line, the muted
  // label, or a model item, with where the model's item sits.
  function rows() {
    var out = [];
    var section = 'used';
    Array.prototype.forEach.call(document.querySelectorAll('#' + LIST + ' > li'), function (li) {
      if (li.classList.contains('lp-held')) { out.push({ kind: 'held', id: null }); return; }
      var cause = li.querySelector(':scope > .models-cause');
      if (cause) {
        out.push({ kind: 'cause', id: cause.id, text: textIn(cause, '.models-cause-text'),
          subject: textIn(cause, '.models-cause-subject'), lead: cause.firstElementChild.className,
          count: textIn(cause, '.models-cause-count'), fix: textIn(cause, '.models-cause-fix'),
          fix_code: codeOf(cause.querySelector('.models-cause-fix')),
          fix_shown: fixShownOf(cause.querySelector('.models-cause-fix')),
          remediation: remediationOf(cause) });
        return;
      }
      if (li.querySelector(':scope > .models-unused-label')) { section = 'unused'; return; }
      var btn = li.querySelector(':scope > .lp-item');
      var side = btn.querySelector('.lp-side');
      out.push({
        kind: 'model',
        section: section,
        id: btn.id,
        upstream: textIn(btn, '.models-upstream'),
        name: btn.computedName,
        lane_count: textIn(btn, '.models-sub-lanes'),
        state: d.shownText(side),
        state_lines: Array.prototype.map.call(side.querySelectorAll('.models-state'), function (n) {
          return d.shownText(n);
        }),
        links: btn.querySelectorAll('a').length,
        current: btn.getAttribute('aria-current'),
        tab_index: btn.tabIndex,
        controls: btn.getAttribute('aria-controls')
      });
    });
    return out;
  }

  function seen() {
    var body = document.getElementById('body-models');
    var unused = document.getElementById('models-unused');
    var head = body.querySelector('[data-unit="models-lanes"] > .card-head');
    var pane = document.getElementById(PANE);
    return {
      title: head ? textIn(head, '.card-title') : null,
      hint: head ? textIn(head, '.card-hint') : null,
      pane_is_card: !!pane && pane.classList.contains('card'),
      chips: body.querySelectorAll('.hchip').length,
      rows: rows(),
      pane: paneOf(),
      unused: unused ? unused.textContent : null,
      error_cards: body.querySelectorAll('.unavailable-msg, .incompatible-msg').length,
      tables: body.querySelectorAll('table').length,
      caps: caps(body)
    };
  }

  // Every refusal and capability row in the pane, with its tooltip.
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

  d.scenario('models-rows', function () {
    if (opts.holdLanesQuery) { return heldRows(); }
    return d.waitUntil('the model list', lanesDrawn).then(lanesQueryAnswered)
      .then(function () { return d.sleep(300); }).then(seen);
  });

  // The view while the per-model read is held: 3 s after the models
  // answered, then once the held read has timed out and the list draws.
  function heldRows() {
    var out = {};
    return d.waitUntil('the models answer', function () {
      return !!document.querySelector('#body-models .card-head');
    }).then(function () {
      return d.sleep(3000);
    }).then(function () {
      var body = document.getElementById('body-models');
      out.held = { list: !!document.getElementById(LIST), skeleton: !!body.querySelector('.skeleton'),
        title: textIn(body, '.card-title'), rows: document.getElementById(LIST) ? rows() : [] };
      return d.waitUntil('the model list', lanesDrawn, 30000);
    }).then(function () {
      out.failed = seen();
      return out;
    });
  }

  // A node's layout box on the page, through its offset parents, so an
  // entrance transform still running does not count.
  function layoutPlace(node) {
    var top = 0;
    var left = 0;
    var width = node.offsetWidth;
    for (; node; node = node.offsetParent) { top += node.offsetTop; left += node.offsetLeft; }
    return { top: top, left: left, width: width };
  }

  // Where each entry of the list and the section head sit on the page, by
  // id (a cause line's or an item's), with the pane's presence and how it
  // is drawn, and how many columns the list's grid lays out (two when the
  // pane stands beside the list, one when it stacks).
  function listPlaces() {
    var places = {};
    var head = document.querySelector('#body-models [data-unit="models-lanes"] > .card-head');
    if (head) { places.head = layoutPlace(head).top; }
    Array.prototype.forEach.call(document.querySelectorAll('#' + LIST + ' > li'), function (li) {
      var node = li.querySelector('[id]');
      if (node) { places[node.id] = layoutPlace(node); }
    });
    var list = document.getElementById(LIST);
    var grid = list ? list.parentElement : null;
    return {
      places: places,
      pane: !!document.getElementById(PANE),
      pane_drawn: paneDrawn(),
      grid_columns: grid ? getComputedStyle(grid).gridTemplateColumns.split(' ').length : null,
      rows: rows()
    };
  }

  // The pane as laid out: null when it is absent or not displayed, else its
  // box and its heading's, what it holds, and whether it is a child of the
  // list's grid.
  function paneDrawn() {
    var pane = document.getElementById(PANE);
    if (!pane || !pane.offsetParent) { return null; }
    var title = document.getElementById(PANE + '-title');
    var grid = pane.parentElement;
    var list = document.getElementById(LIST);
    return {
      box: layoutPlace(pane),
      title: title ? { box: layoutPlace(title), text: title.textContent } : null,
      in_grid: !!grid && grid.classList.contains('lp') && !!list && list.parentElement === grid,
      card: pane.classList.contains('card'),
      busy: pane.getAttribute('aria-busy'),
      skeleton: !!pane.querySelector(':scope > .skeleton'),
      loading_text: Array.prototype.map.call(pane.querySelectorAll(':scope > .sr-only'), function (n) {
        return n.textContent;
      }),
      lanes: pane.querySelectorAll('.models-lane').length,
      current: (function () {
        var cur = document.querySelector('#' + LIST + ' .lp-item[aria-current="true"]');
        return cur ? textIn(cur, '.models-upstream') : null;
      })()
    };
  }

  // The list while the seven-day read is held, and again once it answered.
  d.scenario('models-held-causes', function () {
    var out = {};
    var body = document.getElementById('body-models');
    return d.waitUntil('the held list', function () {
      return !!document.getElementById(LIST) && !!body.querySelector('.skeleton');
    }).then(function () {
      out.held = listPlaces();
      out.held.query_answered = !!window.routectlModelsAnswered;
      return d.waitUntil('the whole list', lanesDrawn, 30000);
    }).then(function () {
      return d.sleep(300);
    }).then(function () {
      out.landed = listPlaces();
      out.inner_width = window.innerWidth;
      return out;
    });
  });

  // What a pick leaves: the marked item, focus, the announcement, whether
  // the pane is displayed and fading, and the page's scroll.
  function pickTrace() {
    var pane = document.getElementById(PANE);
    var p = picture();
    return {
      current: p.current,
      focused: p.focused,
      announce: p.announce,
      fading: p.fading,
      scroll_y: p.scroll_y,
      pane_displayed: !!pane && !!pane.offsetParent,
      pane_upstream: p.pane_upstream
    };
  }

  // The second model picked from the keyboard's place while the seven-day
  // read is held, then the third once it answered.
  d.scenario('models-held-pick', function () {
    var out = {};
    var body = document.getElementById('body-models');
    function pickFocused(at) {
      var target = itemButtons()[at];
      var upstream = textIn(target, '.models-upstream');
      target.focus();
      target.click();
      return d.sleep(100).then(function () {
        var trace = pickTrace();
        trace.target = upstream;
        trace.focus_on_target = document.activeElement === itemOf(upstream);
        return trace;
      });
    }
    return d.waitUntil('the held list', function () {
      return !!document.getElementById(LIST) && !!body.querySelector('.skeleton');
    }).then(function () {
      out.before = pickTrace();
      return pickFocused(1);
    }).then(function (trace) {
      out.held = trace;
      out.held.query_answered = !!window.routectlModelsAnswered;
      return d.waitUntil('the whole list', lanesDrawn, 30000);
    }).then(function () {
      return d.sleep(300);
    }).then(function () {
      return pickFocused(2);
    }).then(function (trace) {
      out.landed = trace;
      out.inner_width = window.innerWidth;
      return out;
    });
  });

  // Every model picked in turn, its pane read each time.
  function everyPane() {
    var panes = [];
    var step = Promise.resolve();
    itemButtons().forEach(function (b) {
      var upstream = textIn(b, '.models-upstream');
      step = step.then(function () { return pick(upstream); }).then(function () {
        panes.push(paneOf());
      });
    });
    return step.then(function () { return panes; });
  }

  // The view, then every model's pane.
  d.scenario('models-panes', function () {
    var out = null;
    return settled().then(function () {
      out = seen();
      return everyPane();
    }).then(function (panes) {
      out.panes = panes;
      return out;
    });
  });

  // Every model's pane, then the Models badge and Doctor's model-problem row.
  d.scenario('models-fleet', function () {
    var out = null;
    return settled().then(function () {
      out = seen();
      return everyPane();
    }).then(function (panes) {
      out.panes = panes;
      var badge = document.getElementById('badge-models');
      out.models_badge = badge.hidden ? null : badge.textContent;
      document.getElementById('tab-doctor').click();
      return d.waitUntil('the doctor model-problem count', function () {
        return document.querySelector('#body-doctor .docmodels-count');
      });
    }).then(function () {
      out.doctor_count = document.querySelector('#body-doctor .docmodels-count').textContent;
      out.doctor_lanes = textIn(document, '#body-doctor .docmodels-lanes');
      return out;
    });
  });

  // ---- capability rows ---------------------------------------------------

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
        font_family: getComputedStyle(name).fontFamily,
        font_size: getComputedStyle(name).fontSize
      };
    });
  }

  // Digits grouped in threes (`4,096`, `1,234,567`): one figure, so its
  // commas join nothing.
  var GROUPED_FIGURE = /(?<!\d)\d{1,3}(?:,\d{3})+(?!\d)/g;

  // How many commas in `text` join two values: every comma outside a
  // grouped figure, with or without a space after it.
  function joiningCommas(text) {
    return (text.replace(GROUPED_FIGURE, '').match(/,/g) || []).length;
  }

  // Strings whose joining commas the counter must count, and grouped
  // figures it must not, read by the same counter as the lanes.
  var COMMA_CONTROLS = ['search,thinking', 'web search, thinking', '4,096 tokens', '1,234,567'];

  // A lane's capability rows and changed paths, and what a chip or a comma
  // joining two values would leave in its capability rows.
  function laneLists(block) {
    var caps = block.querySelectorAll(':scope > .models-lane-rows > .models-cap');
    var capText = Array.prototype.map.call(caps, function (n) { return n.textContent; }).join('|');
    var heads = laneOf(block).heads;
    var unseen = block.querySelectorAll(':scope > .models-lane-rows > .models-unseen');
    return {
      id: block.id,
      heads: heads,
      unseen: Array.prototype.map.call(unseen, function (row) {
        return { text: d.shownText(row), keys: row.title.split('\n') };
      }),
      cap_blocks: heads.filter(function (h) { return h === 'Capabilities'; }).length,
      caps: listRows(block, ':scope > .models-lane-rows > .models-cap', '.models-cap-name', '.models-cap-verdict'),
      paths: listRows(block, ':scope > .models-lane-rows > .models-path', '.models-path-name', '.models-path-count'),
      chips: block.querySelectorAll('.hchip, .hchips').length,
      commas: joiningCommas(capText)
    };
  }

  // Every model picked in turn, each lane's lists read from its pane.
  d.scenario('models-caps', function () {
    var lanes = [];
    return settled().then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () {
          var blocks = document.querySelectorAll('#' + PANE + ' .models-lane');
          lanes = lanes.concat(Array.prototype.map.call(blocks, laneLists));
        });
      });
      return step;
    }).then(function () {
      var controls = {};
      COMMA_CONTROLS.forEach(function (text) { controls[text] = joiningCommas(text); });
      return { lanes: lanes, comma_controls: controls };
    });
  });

  // ---- every lane of a pane shares one layout --------------------------------

  // Where a lane draws: its entry name, and per row the name's left edge,
  // the value's left and right edges, and whether the value is a count.
  function panelLanes() {
    return Array.prototype.map.call(document.querySelectorAll('#' + PANE + ' .models-lane'), function (lane) {
      var head = lane.querySelector(':scope > .models-lane-head');
      return {
        label: head.textContent,
        label_box: box(head),
        rows: laneRows(lane).map(function (row) {
          var name = row.querySelector(':scope > .models-row-name');
          var value = row.querySelector(':scope > .models-row-value');
          var shown = value.firstElementChild || value;
          return {
            name: name.textContent,
            name_box: box(name),
            value_box: box(value),
            shown_box: box(shown),
            is_count: value.classList.contains('models-row-value--count'),
            has_value: d.shownText(value) !== ''
          };
        })
      };
    });
  }

  // Every model picked in turn, reading where its pane draws each lane.
  d.scenario('models-panels', function () {
    var panels = [];
    return settled().then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () {
          var pane = document.getElementById(PANE);
          panels.push({ upstream: upstream, pane_box: box(pane),
            pane_scrolls_sideways: pane.scrollWidth > pane.clientWidth + 1,
            lanes: panelLanes() });
        });
      });
      return step;
    }).then(function () {
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways: document.documentElement.scrollWidth > document.documentElement.clientWidth,
        panels: panels
      };
    });
  });

  // ---- no word breaks inside itself ----------------------------------------

  // Where `el`'s text moves to a new line between two characters neither of
  // which is a space, unless the first is one of `after`.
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

  var WORD_KINDS = {
    capability: { selector: '.models-cap-name', after: '' },
    verdict: { selector: '.models-cap-verdict', after: '' },
    model: { selector: '.models-upstream', after: '.:' },
    nickname: { selector: '.models-link', after: '' },
    path: { selector: '.models-path-name', after: '_' + String.fromCharCode(47) }
  };

  // The distinct lines `node`'s text sits on.
  function linesOf(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    var tops = [];
    Array.prototype.forEach.call(range.getClientRects(), function (r) {
      if (r.width > 0 && tops.every(function (t) { return Math.abs(t - r.top) > r.height / 2; })) {
        tops.push(r.top);
      }
    });
    return tops.length;
  }

  // The longest changed-field path drawn so far, and how many lines it
  // takes.
  var longestPath = null;

  function wordsNow(kinds) {
    Array.prototype.forEach.call(document.querySelectorAll('#' + PANE + ' .models-path-name'), function (n) {
      if (longestPath && longestPath.text.length >= n.textContent.length) { return; }
      longestPath = { text: n.textContent, lines: linesOf(n) };
    });
    Object.keys(WORD_KINDS).forEach(function (kind) {
      var nodes = document.querySelectorAll('#body-models ' + WORD_KINDS[kind].selector);
      Array.prototype.forEach.call(nodes, function (n) {
        kinds[kind].drawn += 1;
        kinds[kind].broken = kinds[kind].broken.concat(midWordBreaks(n, WORD_KINDS[kind].after));
      });
    });
  }

  // The longest model id in the list, with its right edge against the list's.
  function longestModelId() {
    var best = null;
    Array.prototype.forEach.call(document.querySelectorAll('#' + LIST + ' .models-upstream'), function (n) {
      if (best && best.text.length >= n.textContent.length) { return; }
      best = { text: n.textContent, right: n.getBoundingClientRect().right,
        item_right: n.closest('.lp-item').getBoundingClientRect().right };
    });
    return best;
  }

  // ---- a long id's last line ---------------------------------------------------

  // The text of each line `node` draws, top to bottom.
  function lineTexts(node) {
    var lines = [];
    var walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
    for (var t = walker.nextNode(); t; t = walker.nextNode()) {
      for (var i = 0; i < t.data.length; i++) {
        var range = document.createRange();
        range.setStart(t, i);
        range.setEnd(t, i + 1);
        var rect = range.getClientRects()[0];
        if (!rect) { continue; }
        var last = lines[lines.length - 1];
        if (!last || rect.top - last.top > rect.height / 2) {
          lines.push({ top: rect.top, text: t.data.charAt(i) });
        } else {
          last.text += t.data.charAt(i);
        }
      }
    }
    return lines.map(function (l) { return l.text; });
  }

  // `node` squeezed to each width from `fromCh` to `toCh` characters in
  // turn, as a narrow column or a large text size would squeeze it, with the
  // lines it draws at each width that wraps it.
  function squeezed(node, fromCh, toCh) {
    var out = [];
    var keep = node.getAttribute('style');
    node.style.display = 'inline-block';
    for (var ch = fromCh; ch <= toCh; ch++) {
      node.style.width = ch + 'ch';
      var lines = lineTexts(node);
      if (lines.length > 1) { out.push({ width_ch: ch, lines: lines }); }
    }
    if (keep === null) { node.removeAttribute('style'); } else { node.setAttribute('style', keep); }
    return out;
  }

  // The dense case's longest model id, picked, and squeezed in the list and
  // in the pane's title.
  d.scenario('models-id-tail', function () {
    var id = window.routectlLongId;
    return settled().then(function () { return pick(id); }).then(function () {
      var item = itemOf(id).querySelector('.models-upstream');
      var title = document.querySelector('#' + PANE + '-title .models-upstream');
      return {
        list: squeezed(item, 4, id.length + 2),
        pane: title ? squeezed(title, 4, id.length + 2) : null,
        list_text: item.textContent,
        pane_text: title ? title.textContent : null
      };
    });
  });

  // Every model picked in turn, reading, per kind of word, how many were
  // drawn and every one split across lines mid-word, in the list and pane.
  d.scenario('models-words', function () {
    var kinds = {};
    Object.keys(WORD_KINDS).forEach(function (k) { kinds[k] = { drawn: 0, broken: [] }; });
    return settled().then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () { wordsNow(kinds); });
      });
      return step;
    }).then(function () {
      return {
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
        page_scrolls_sideways:
          document.documentElement.scrollWidth > document.documentElement.clientWidth,
        kinds: kinds,
        longest_id: longestModelId(),
        longest_path: longestPath
      };
    });
  });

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

  function faintColor() {
    var probe = document.createElement('span');
    probe.style.color = 'var(--faint)';
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    probe.remove();
    return color;
  }

  d.scenario('models-absent', function () {
    return settled().then(function () {
      var absent = document.querySelectorAll('#' + PANE + ' .models-absent');
      return {
        upstream: paneUpstream(),
        faint: faintColor(),
        absent: Array.prototype.map.call(absent, function (n) {
          return { shown: d.shownText(n), name: d.accessibleName(n), color: getComputedStyle(n).color };
        })
      };
    });
  });

  function linkLook() {
    var link = document.querySelector('#' + PANE + ' .models-link');
    if (!link) { throw new Error('no nickname link in the pane'); }
    var rest = getComputedStyle(link);
    var out = { weight: rest.fontWeight, decoration: rest.textDecorationLine };
    link.focus();
    var focused = getComputedStyle(link);
    out.focus_visible = link.matches(':focus-visible');
    out.focus_decoration = focused.textDecorationLine;
    out.focus_outline = focused.outlineStyle + ' ' + focused.outlineWidth;
    link.blur();
    return out;
  }

  d.scenario('models-link-look', function () {
    return settled().then(linkLook);
  });

  function focusedId() {
    var node = document.activeElement;
    return node === document.body ? 'body' : (node.id || node.tagName.toLowerCase());
  }

  // Pick the sonnet model, follow its nickname's link from the keyboard
  // (focused, then activated) and read Traffic once its QUERY answered,
  // then again after the next refresh.
  d.scenario('models-link', function () {
    var href = null;
    var out = {};
    var link = null;
    return settled().then(function () { return pick('claude-sonnet-4-5'); }).then(function () {
      link = Array.prototype.filter.call(document.querySelectorAll('#' + PANE + ' .models-link'), function (a) {
        return a.textContent === 'sonnet';
      })[0];
      if (!link) { throw new Error('no sonnet link'); }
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

  // Every nickname link's address, every model picked in turn.
  d.scenario('models-link-hrefs', function () {
    var hrefs = [];
    return d.waitUntil('the model list', lanesDrawn).then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () {
          Array.prototype.forEach.call(document.querySelectorAll('#' + PANE + ' .models-link'), function (a) {
            hrefs.push(a.getAttribute('href'));
          });
        });
      });
      return step;
    }).then(function () { return { hrefs: hrefs }; });
  });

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

  d.scenario('models-fault', function () {
    return d.waitUntil('the section drawn', function () {
      var body = document.getElementById('body-models');
      return !body.querySelector('.skeleton') &&
        (body.querySelector('.unavailable-msg') || document.getElementById(LIST));
    }).then(function () {
      var body = document.getElementById('body-models');
      return {
        error_cards: body.querySelectorAll('.unavailable-msg').length,
        lists: body.querySelectorAll('.lp-list').length
      };
    });
  });

  // ---- the pick and its survival -------------------------------------------

  // What a refresh or a pick may leave behind: the announcement region's
  // text, how often it was written, where focus is, whether the pane fades
  // and where the page and the pane are scrolled.
  var announceWrites = 0;
  new MutationObserver(function (records) { announceWrites += records.length; })
    .observe(document.getElementById('pick-announce'), { childList: true, characterData: true, subtree: true });

  function picture() {
    var pane = document.getElementById(PANE);
    var current = document.querySelectorAll('#' + LIST + ' .lp-item[aria-current="true"]');
    return {
      pane_upstream: paneUpstream(),
      current: Array.prototype.map.call(current, function (b) { return textIn(b, '.models-upstream'); }),
      tab_stops: itemButtons().filter(function (b) { return b.tabIndex === 0; }).map(function (b) {
        return textIn(b, '.models-upstream');
      }),
      focused: focusedId(),
      announce: document.getElementById('pick-announce').textContent,
      announce_writes: announceWrites,
      fading: !!pane && pane.classList.contains('lp-fade'),
      animation: pane ? getComputedStyle(pane).animationName : null,
      animation_ms: pane ? parseFloat(getComputedStyle(pane).animationDuration) * 1000 : null,
      pane_opacity: pane ? getComputedStyle(pane).opacity : null,
      scroll_y: window.scrollY,
      pane_scroll: pane ? pane.scrollTop : null
    };
  }

  function key(name) {
    var target = document.activeElement;
    var ev = new KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true });
    target.dispatchEvent(ev);
    return ev.defaultPrevented;
  }

  // Load, then move along the list with the arrow keys and Home and End,
  // then commit once with Enter and once with Space; then two refreshes.
  d.scenario('models-keys', function () {
    var out = {};
    return settled().then(function () {
      out.load = picture();
      out.first_item = textIn(itemButtons()[0], '.models-upstream');
      out.items = itemButtons().length;
      itemButtons()[0].focus();
      var moves = [];
      ['ArrowDown', 'ArrowDown', 'ArrowUp', 'End', 'Home', 'ArrowDown'].forEach(function (k) {
        var held = key(k);
        var p = picture();
        p.key = k;
        p.held = held;
        moves.push(p);
      });
      out.moves = moves;
      out.enter_target = textIn(document.activeElement, '.models-upstream');
      out.enter_held = key('Enter');
      return d.sleep(50);
    }).then(function () {
      out.after_enter = picture();
      out.space_target = textIn(itemButtons()[2], '.models-upstream');
      itemButtons()[2].focus();
      out.space_held = key(' ');
      return d.sleep(50);
    }).then(function () {
      out.after_space = picture();
      return d.acrossRounds('/status', 2, picture);
    }).then(function (rounds) {
      out.refresh = rounds;
      return out;
    });
  });

  // A pick of the second item, then two refreshes, a re-order, and a view
  // switch and back, reading the same pane, button and pane scroll each time.
  d.scenario('models-survive', function () {
    var out = {};
    var pane = null;
    var btn = null;
    function same() {
      var p = picture();
      p.same_pane = document.getElementById(PANE) === pane && pane.isConnected;
      p.same_button = !!btn && itemOf(out.picked) === btn && btn.isConnected;
      p.button_focused = document.activeElement === btn;
      p.order = itemButtons().map(function (b) { return textIn(b, '.models-upstream'); });
      p.state = btn ? d.shownText(btn.querySelector('.lp-side')) : null;
      return p;
    }
    return settled().then(function () {
      out.picked = opts.survivor;
      btn = itemOf(out.picked);
      btn.focus();
      btn.click();
      return d.waitUntil('the pick', function () { return paneUpstream() === out.picked; });
    }).then(function () {
      pane = document.getElementById(PANE);
      pane.scrollTop = 40;
      out.pane_scroll_set = pane.scrollTop;
      out.pane_scrollable = pane.scrollHeight > pane.clientHeight;
      return d.acrossRounds('/status', 2, same);
    }).then(function (rounds) {
      out.refreshes = rounds;
      fleetMoved = true;
      return d.waitFor('/status', 2).then(function () { out.reordered = same(); });
    }).then(function () {
      document.getElementById('tab-traffic').click();
      return d.waitUntil('Traffic', function () { return document.getElementById('traffic-groups'); });
    }).then(function () {
      document.getElementById('tab-models').click();
      return d.waitUntil('Models again', lanesDrawn).then(function () { return d.sleep(300); });
    }).then(function () {
      out.after_switch = same();
      btn.focus();
      out.after_switch_refocus = document.activeElement === itemOf(out.picked);
      var other = itemButtons().filter(function (b) { return b !== btn; })[0];
      pane = document.getElementById(PANE);
      pane.scrollTop = 40;
      out.scroll_before_pick = pane.scrollTop;
      other.click();
      return d.sleep(50);
    }).then(function () {
      out.after_pick = picture();
      return out;
    });
  });

  // A pick, then the picked model gone from the answers for two rounds,
  // then back.
  d.scenario('models-fallback', function () {
    var out = {};
    return settled().then(function () {
      out.picked = textIn(itemButtons()[1], '.models-upstream');
      out.first = textIn(itemButtons()[0], '.models-upstream');
      return pick(out.picked);
    }).then(function () {
      document.activeElement.blur();
      window.scrollTo(0, 0);
      out.before = picture();
      dropped.push(out.picked);
      return d.waitFor('/status', 1);
    }).then(function () {
      out.gone = picture();
      return d.waitFor('/status', 1);
    }).then(function () {
      out.gone_again = picture();
      dropped.length = 0;
      return d.waitFor('/status', 1);
    }).then(function () {
      out.back = picture();
      return out;
    });
  });

  // Whether the page has taken the top bar's current height into
  // --topbar-h, which its observer delivers a frame after the bar settles.
  function barMeasured() {
    var bar = document.getElementById('topbar').getBoundingClientRect().height;
    var token = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--topbar-h'));
    return Math.abs(bar - token) < 1;
  }

  // A pick in the window the test sized, then where the pane and focus are.
  d.scenario('models-layout', function () {
    var out = {};
    return settled().then(function () {
      return d.waitUntil('the top bar measured', barMeasured);
    }).then(function () {
      var list = document.getElementById(LIST);
      var pane = document.getElementById(PANE);
      var room = document.createElement('div');
      room.style.height = '4000px';
      document.querySelector('main').appendChild(room);
      out.inner_width = window.innerWidth;
      out.root_font_px = parseFloat(getComputedStyle(document.documentElement).fontSize);
      out.page_scrolls_sideways =
        document.documentElement.scrollWidth > document.documentElement.clientWidth;
      out.list = box(list);
      out.pane = box(pane);
      out.pane_position = getComputedStyle(pane).position;
      // Scroll the list's top half the sticky range past the bar, so the
      // pane is held while the list still runs on below it.
      var bar = document.getElementById('topbar').getBoundingClientRect().bottom;
      var range = Math.max(0, list.getBoundingClientRect().height - pane.getBoundingClientRect().height);
      out.sticky_range = range;
      window.scrollTo(0, window.scrollY + list.getBoundingClientRect().top - bar + range / 2);
      return d.sleep(100);
    }).then(function () {
      out.topbar_h = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--topbar-h'));
      out.topbar_bottom = document.getElementById('topbar').getBoundingClientRect().bottom;
      out.scrolled_pane = box(document.getElementById(PANE));
      out.scrolled_list = box(document.getElementById(LIST));
      window.scrollTo(0, 0);
      return d.sleep(100);
    }).then(function () {
      var target = itemButtons()[itemButtons().length - 1];
      out.target = textIn(target, '.models-upstream');
      target.focus();
      out.before_pick = picture();
      target.click();
      return d.sleep(100);
    }).then(function () {
      var pane = document.getElementById(PANE);
      out.after_pick = picture();
      out.pane_top_after_pick = pane.getBoundingClientRect().top;

      out.window_height = window.innerHeight;
      return out;
    });
  });

  // The sonnet model picked, then two changed rounds of one lane's transit
  // count, reading the pane node and the lane's count each round.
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
    var pane = null;
    return d.waitUntil('the model list', lanesDrawn).then(function () {
      return pick('claude-sonnet-4-5');
    }).then(function () {
      pane = document.getElementById(PANE);
      return d.acrossRounds('/status', 2, function () {
        var now = paneOf();
        return {
          same_node: document.getElementById(PANE) === pane && pane.isConnected,
          upstream: now.upstream,
          text: now.text,
          figure: now.lanes.map(function (l) { return l.pairs['Changed in transit'] || ''; }).join('|')
        };
      });
    });
  });

  // A model of the muted section picked, then every later per-model QUERY
  // failing: the section and the pane read once the first failure applied
  // and again after the next round.
  d.scenario('models-stale-fold', function () {
    var pane = null;
    var picked = null;
    function observe() {
      var row = rows().filter(function (r) { return r.upstream === picked; })[0];
      return {
        failed: lanesFailed,
        unused: textIn(document, '#models-unused'),
        section: row ? row.section : null,
        same_pane: !!pane && document.getElementById(PANE) === pane && pane.isConnected,
        pane_upstream: paneUpstream()
      };
    }
    return settled().then(function () {
      var row = rows().filter(function (r) { return r.section === 'unused'; })[0];
      if (!row) { throw new Error('no model in the muted section'); }
      picked = row.upstream;
      return pick(picked);
    }).then(function () {
      pane = document.getElementById(PANE);
      var before = observe();
      failLanes = true;
      return d.waitUntil('a failed per-model QUERY', function () { return lanesFailed > 0; })
        .then(function () { return d.sleep(300); })
        .then(function () {
          var failedOnce = observe();
          return d.waitFor('/status', 1).then(function () {
            return { picked: picked, before: before, failed_once: failedOnce, next_round: observe() };
          });
        });
    });
  });

  // ---- one value per row -------------------------------------------------

  function isHidden(node) {
    return !!node.closest && !!node.closest('.sr-only');
  }

  // The one note whose fixed wording carries a comma inside a single value.
  var STORED_NOTE = 'Stored, not in use';

  // What breaks "one thing per row" under `root`: a text node joining two
  // values with a comma outside a grouped figure (other than a text node
  // that is exactly the stored note), a chip, an entry of a lane that is not a row, and a row with
  // other than one name and one value cell, or whose value cell holds more
  // than one element.
  function rowFaults(root) {
    var faults = [];
    var walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    var node;
    while ((node = walker.nextNode())) {
      if (node.data !== STORED_NOTE && joiningCommas(node.data) > 0) { faults.push('comma: ' + node.data); }
    }
    if (root.querySelector('.hchip, .hchips, .chip')) { faults.push('chip'); }
    Array.prototype.forEach.call(root.querySelectorAll('.models-lane-rows > *'), function (row) {
      if (!row.classList.contains('models-row')) { faults.push('not a row: ' + row.className); }
    });
    Array.prototype.forEach.call(root.querySelectorAll('.models-row'), function (row) {
      var names = row.querySelectorAll(':scope > .models-row-name').length;
      var values = row.querySelectorAll(':scope > .models-row-value');
      if (names !== 1 || values.length !== 1) {
        faults.push('cells: ' + row.textContent);
        return;
      }
      var parts = Array.prototype.filter.call(values[0].children, function (c) { return !isHidden(c); });
      if (parts.length > 1) { faults.push('values: ' + row.textContent); }
      if (row.querySelectorAll('.models-note').length > 1) { faults.push('notes: ' + row.textContent); }
    });
    return faults;
  }

  // A lane block planted with a row of two comma-joined values, one joined
  // with no space, a row that extends the stored note into a comma list,
  // and a row of two value elements, as controls the check must report;
  // and a row that is exactly the stored note and one of a grouped figure,
  // which it must not.
  function plantedLane() {
    var lane = document.createElement('div');
    lane.className = 'models-lane';
    var rowsEl = document.createElement('div');
    rowsEl.className = 'models-lane-rows';
    var comma = document.createElement('div');
    comma.className = 'models-row';
    comma.appendChild(document.createElement('span')).className = 'models-row-name';
    comma.appendChild(document.createElement('span')).className = 'models-row-value';
    comma.lastChild.textContent = 'web search, thinking';
    var tight = comma.cloneNode(true);
    tight.lastChild.textContent = 'search,thinking';
    var figure = comma.cloneNode(true);
    figure.lastChild.textContent = '1,234,567 tokens';
    var extended = comma.cloneNode(true);
    extended.lastChild.textContent = STORED_NOTE + ', thinking';
    var stored = comma.cloneNode(true);
    stored.lastChild.textContent = STORED_NOTE;
    var two = comma.cloneNode(true);
    two.lastChild.textContent = '';
    two.lastChild.appendChild(document.createElement('span')).textContent = 'works';
    two.lastChild.appendChild(document.createElement('span')).textContent = 'refused';
    rowsEl.appendChild(comma);
    rowsEl.appendChild(tight);
    rowsEl.appendChild(figure);
    rowsEl.appendChild(extended);
    rowsEl.appendChild(stored);
    rowsEl.appendChild(two);
    lane.appendChild(rowsEl);
    return lane;
  }

  // Every model picked in turn: each pane's faults, how many rows it held,
  // and each lane's capability and refusal rows; then the planted control.
  d.scenario('models-one-per-row', function () {
    var panes = [];
    return settled().then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () {
          var pane = document.getElementById(PANE);
          panes.push({
            upstream: upstream,
            faults: rowFaults(pane),
            rows: pane.querySelectorAll('.models-row').length,
            notes: Array.prototype.map.call(pane.querySelectorAll('.models-note'), d.shownText),
            lanes: Array.prototype.map.call(pane.querySelectorAll('.models-lane'), laneOf)
          });
        });
      });
      return step;
    }).then(function () {
      var planted = plantedLane();
      document.getElementById(PANE).appendChild(planted);
      var control = rowFaults(planted);
      planted.remove();
      return { panes: panes, control: control };
    });
  });

  // ---- evidence words ----------------------------------------------------

  // Where the text of `node` is drawn, first line to last, or null for none.
  function textBox(node) {
    var range = document.createRange();
    range.selectNodeContents(node);
    var rects = Array.prototype.slice.call(range.getClientRects());
    if (!rects.length) { return null; }
    return {
      top: Math.min.apply(null, rects.map(function (r) { return r.top; })),
      bottom: Math.max.apply(null, rects.map(function (r) { return r.bottom; })),
      line: rects[0].height
    };
  }

  // The rows of a lane as drawn, a note as an entry of its own after the row
  // that holds it.
  function evidenceRows(block) {
    var out = [];
    laneRows(block).forEach(function (row) {
      out.push(evidenceRow(row));
      var note = row.querySelector(':scope > .models-note');
      if (note) { out.push(evidenceNote(row, note)); }
    });
    return out;
  }

  function evidenceNote(row, note) {
    return {
      kind: 'note',
      value: d.shownText(note),
      title: note.title,
      tab_index: note.tabIndex,
      follows_value: note.previousElementSibling === row.querySelector(':scope > .models-row-value'),
      row_text: row.textContent,
      name_box: box(row.querySelector(':scope > .models-row-name')),
      value_box: box(note),
      value_text: textBox(note),
      row_box: box(row)
    };
  }

  // One row of a lane as drawn: a capability row or another, its two cells'
  // shown text and boxes, where their text is drawn, its name cell's element,
  // its tooltip, its place in the tab order and its mark.
  function evidenceRow(row) {
    var name = row.querySelector(':scope > .models-row-name');
    var value = row.querySelector(':scope > .models-row-value');
    var kind = 'other';
    if (row.classList.contains('models-cap')) { kind = 'cap'; }
    return {
      kind: kind,
      name: d.shownText(name),
      name_tag: name ? name.tagName.toLowerCase() : null,
      value: d.shownText(value),
      title: row.title,
      tab_index: row.tabIndex,
      unsupported: row.classList.contains('models-cap--unsupported'),
      name_box: box(name),
      value_box: box(value),
      name_text: textBox(name),
      value_text: textBox(value),
      row_box: box(row)
    };
  }

  // What a copy of the lane's rows holds.
  function copiedRows(block) {
    var selection = window.getSelection();
    selection.selectAllChildren(block.querySelector(':scope > .models-lane-rows'));
    var text = selection.toString();
    selection.removeAllRanges();
    return text;
  }

  // The picked pane's lanes row by row, its text as shown, where focus is,
  // whether anything scrolls sideways, and what breaks one value per row in
  // it.
  function evidenceView() {
    var pane = document.getElementById(PANE);
    return {
      pane_upstream: paneUpstream(),
      faults: rowFaults(pane),
      text: d.shownText(pane),
      focused: activeItem(),
      inner_width: window.innerWidth,
      page_scrolls_sideways: document.documentElement.scrollWidth > document.documentElement.clientWidth,
      pane_scrolls_sideways: pane.scrollWidth > pane.clientWidth + 1,
      lanes: Array.prototype.map.call(pane.querySelectorAll('.models-lane'), function (block) {
        var head = block.querySelector(':scope > .models-lane-head');
        return { label: head.textContent, rows: evidenceRows(block),
          copied: copiedRows(block) };
      })
    };
  }

  // Each model picked in turn, its pane read.
  d.scenario('models-evidence', function () {
    var panes = [];
    return settled().then(function () {
      var step = Promise.resolve();
      itemButtons().forEach(function (b) {
        var upstream = textIn(b, '.models-upstream');
        step = step.then(function () { return pick(upstream); }).then(function () {
          panes.push(evidenceView());
        });
      });
      return step;
    }).then(function () { return { panes: panes }; });
  });

  // The evidence model picked and its item focused, read; then each later
  // built round served in turn and read once the page has drawn it.
  d.scenario('models-evidence-swap', function () {
    var views = [];
    return settled().then(function () { return pick(opts.evidenceModel); }).then(function () {
      itemOf(opts.evidenceModel).focus();
      views.push(evidenceView());
      var step = Promise.resolve();
      opts.builtRounds.slice(1).forEach(function () {
        step = step.then(function () {
          builtRound += 1;
          return d.waitFor('/status', 2);
        }).then(function () { views.push(evidenceView()); });
      });
      return step;
    }).then(function () { return { views: views }; });
  });

  // Each list item's state and second line as shown, spoken and laid out.
  function restrictionsView() {
    return {
      root_font_px: parseFloat(getComputedStyle(document.documentElement).fontSize),
      inner_width: window.innerWidth,
      page_scrolls_sideways: document.documentElement.scrollWidth > document.documentElement.clientWidth,
      scroll_y: window.scrollY,
      focused: activeItem(),
      items: itemButtons().map(function (btn) {
        var mark = btn.querySelector('.models-restrictions');
        var lanes = btn.querySelector('.models-sub-lanes');
        return {
          upstream: textIn(btn, '.models-upstream'),
          name: btn.computedName,
          state: d.shownText(btn.querySelector('.lp-side')),
          state_spoken: d.accessibleName(btn.querySelector('.lp-side')),
          lane_count: lanes.textContent,
          sub_spoken: d.accessibleName(btn.querySelector('.lp-sub')),
          described_by_sub: btn.getAttribute('aria-describedby').split(' ')
            .indexOf(btn.querySelector('.lp-sub').id) >= 0,
          mark: mark ? mark.textContent : null,
          mark_color: mark ? getComputedStyle(mark).color : null,
          mark_lines: mark ? linesOf(mark) : 0,
          mark_box: mark ? box(mark) : null,
          lanes_box: box(lanes),
          side_box: box(btn.querySelector('.lp-side')),
          box: box(btn)
        };
      })
    };
  }

  // The first pane read, then the evidence model picked and its item focused
  // and the list read; then each later built round served in turn and read
  // once the page has drawn it.
  d.scenario('models-restrictions', function () {
    var probe = document.createElement('span');
    probe.style.color = 'var(--muted)';
    document.body.appendChild(probe);
    var muted = getComputedStyle(probe).color;
    probe.remove();
    var views = [];
    var firstPane = null;
    return settled().then(function () { return pick(opts.firstPane); }).then(function () {
      firstPane = evidenceView();
      return pick(opts.evidenceModel);
    }).then(function () {
      itemOf(opts.evidenceModel).focus();
      views.push(restrictionsView());
      var step = Promise.resolve();
      opts.builtRounds.slice(1).forEach(function () {
        step = step.then(function () {
          builtRound += 1;
          return d.waitFor('/status', 2);
        }).then(function () { views.push(restrictionsView()); });
      });
      return step;
    }).then(function () { return { views: views, muted: muted, first_pane: firstPane }; });
  });

  // ---- focus through a refresh that drops an item --------------------------

  function activeItem() {
    var node = document.activeElement;
    if (!node || node === document.body) { return 'body'; }
    var item = node.closest('.lp-item');
    return item ? 'item ' + textIn(item, '.models-upstream') : 'id ' + (node.id || node.tagName);
  }

  // A pick, focus moved to another item, that item dropped from the next
  // answer; then focus on the picked item and the picked model dropped;
  // then focus on a tab outside the list and a third model dropped; then
  // nothing focused and a fourth model dropped.
  d.scenario('models-focus-drop', function () {
    var out = {};
    function dropRound(upstream) {
      dropped.push(upstream);
      return d.waitFor('/status', 1).then(function () { return d.sleep(50); });
    }
    return settled().then(function () {
      var names = itemButtons().map(function (b) { return textIn(b, '.models-upstream'); });
      out.first = names[0];
      out.picked = names[1];
      out.focused = names[2];
      out.third = names[3];
      out.fourth = names[4];
      return pick(out.picked);
    }).then(function () {
      itemOf(out.focused).focus();
      out.before = activeItem();
      return dropRound(out.focused);
    }).then(function () {
      out.after_focused_gone = activeItem();
      itemOf(out.picked).focus();
      return dropRound(out.picked);
    }).then(function () {
      out.after_picked_gone = activeItem();
      out.pane_after_picked_gone = paneUpstream();
      document.getElementById('tab-traffic').focus();
      out.outside_before = activeItem();
      return dropRound(out.third);
    }).then(function () {
      out.outside_after = activeItem();
      out.third_listed = !!itemOf(out.third);
      document.activeElement.blur();
      out.nothing_before = activeItem();
      return dropRound(out.fourth);
    }).then(function () {
      out.nothing_after = activeItem();
      out.fourth_listed = !!itemOf(out.fourth);
      return out;
    });
  });

  // ---- a held Enter or Space ---------------------------------------------

  function press(type, name, repeat) {
    var ev = new KeyboardEvent(type, { key: name, repeat: repeat, bubbles: true, cancelable: true });
    document.activeElement.dispatchEvent(ev);
    return ev.defaultPrevented;
  }

  // One press of `name` on `upstream`'s item: one key down, then `repeats`
  // auto-repeated key downs, then the key up. How many picks (clicks on an
  // item) and announcement writes it made, whether the page scrolled, and
  // whether every key event was held back.
  function heldPress(upstream, name, repeats) {
    var btn = itemOf(upstream);
    btn.focus();
    var writes = announceWrites;
    var picks = 0;
    function counted(e) { if (e.target.closest && e.target.closest('.lp-item')) { picks += 1; } }
    document.addEventListener('click', counted, true);
    var scrollY = window.scrollY;
    var held = [press('keydown', name, false)];
    for (var i = 0; i < repeats; i++) { held.push(press('keydown', name, true)); }
    held.push(press('keyup', name, false));
    return d.sleep(50).then(function () {
      document.removeEventListener('click', counted, true);
      return {
        target: upstream,
        pane: paneUpstream(),
        writes: announceWrites - writes,
        picks: picks,
        announce: document.getElementById('pick-announce').textContent,
        scrolled: window.scrollY !== scrollY,
        held: held
      };
    });
  }

  // A single Enter on one item, then Enter and Space each held through
  // three repeats on two others.
  d.scenario('models-held-key', function () {
    var out = {};
    var names = null;
    return settled().then(function () {
      var room = document.createElement('div');
      room.style.height = '4000px';
      document.querySelector('main').appendChild(room);
      names = itemButtons().map(function (b) { return textIn(b, '.models-upstream'); });
      return heldPress(names[1], 'Enter', 0);
    }).then(function (once) {
      out.once = once;
      return heldPress(names[2], 'Enter', 3);
    }).then(function (enter) {
      out.enter = enter;
      return heldPress(names[3], ' ', 3);
    }).then(function (space) {
      out.space = space;
      return out;
    });
  });

  // A list item's state box against the first line of its name.
  function stateBoxOf(btn) {
    var name = btn.querySelector('.lp-name');
    var range = document.createRange();
    range.selectNodeContents(name);
    var first = Array.prototype.filter.call(range.getClientRects(), function (r) { return r.width > 0; })[0];
    var side = btn.querySelector('.lp-side').getBoundingClientRect();
    return {
      upstream: textIn(btn, '.models-upstream'),
      name_lines: linesOf(name),
      side_right: side.right,
      side_top: side.top,
      side_bottom: side.bottom,
      name_line_top: first.top,
      name_line_bottom: first.bottom
    };
  }

  d.scenario('models-state-column', function () {
    return settled().then(function () {
      return {
        inner_width: window.innerWidth,
        items: itemButtons().filter(function (b) { return b.querySelector('.lp-side'); }).map(stateBoxOf)
      };
    });
  });

  // A pick, then the pane's fade read at once.
  d.scenario('models-motion', function () {
    var out = {};
    return settled().then(function () {
      out.load = picture();
      return d.acrossRounds('/status', 1, picture);
    }).then(function (rounds) {
      out.refresh = rounds.rounds[0];
      var target = itemButtons()[1];
      out.target = textIn(target, '.models-upstream');
      target.click();
      return Promise.resolve().then(function () {
        out.at_once = picture();
        return out;
      });
    });
  });
})(window.routectlDriver);
