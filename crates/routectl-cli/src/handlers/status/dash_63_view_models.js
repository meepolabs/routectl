  // ---- view:models -----------------------------------------------------

  // The Models view: one list item per upstream model beside one pane with
  // the picked model's lanes (one per provider entry that sends it). The
  // item rolls its lanes up: how many lanes hold each state that is not ok,
  // worst first, and how many lanes. Models sort worst state first, then by
  // upstream. Lanes the needs-attention list names under one cause sit under
  // one cause line carrying that item's words, counted in lanes; a lane
  // whose problem has cleared shows how long ago, from the list's recovered
  // item that named it. Once the seven-day per-model read has answered
  // (live, or kept as stale), a model none of whose lanes' nicknames carried
  // a request moves to a muted section at the end of the list. Every string
  // is set as text.
  //
  // The attention list and the seven-day read are each guarded the way
  // acctPoolCounts guards health: either one missing costs its own facts
  // (the cause words, the collapse), never the rows and their raw state.
  // The Models badge and Doctor count the raw lanes, never these rows.

  function buildModels() {
    return viewSection('models', modelsSection, 'Model lanes');
  }

  function modelsSection(rec) {
    var rows = rec.data.rows;
    if (!Array.isArray(rows)) { throw new Error('models payload carries no rows'); }
    rows.forEach(modelsCheckRow);
    var startText = modelsStartText(rec.data.started_ms, panelNowMs(rec));
    if (!rows.length) {
      var wrap = markRefreshUnit(document.createElement('div'), 'models-lanes');
      wrap.className = 'ovsection';
      wrap.appendChild(sectionHead('Model lanes', modelsHint(startText)));
      wrap.appendChild(emptyCard('No model lane yet',
        'Each configured model shows here with its state and what it has learned to refuse.'));
      return wrap;
    }
    var ctx = {
      nowMs: panelNowMs(rec),
      startText: startText,
      isLearningOff: rec.data.learning_enabled === false,
      items: modelsAttentionItems(SOURCES.attention),
      used: modelsUsedNicknames(SOURCES[QUERY_MODELS_SOURCE])
    };
    var groups = modelsGroups(rows);
    var held = SOURCES[QUERY_MODELS_SOURCE].state === 'loading';
    if (held && !modelsSettledCount(groups, ctx)) { return modelsHeldList(startText); }
    return modelsListSection(groups, ctx, held);
  }

  // With the seven-day read pending and no model settled ahead of its first
  // movable block, the section is its loading state.
  function modelsHeldList(startText) {
    var wrap = markRefreshUnit(document.createElement('div'), 'models-lanes');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead('Model lanes', modelsHint(startText)));
    wrap.appendChild(skeletonCard());
    return wrap;
  }

  // How many models lead the list in a place the seven-day read cannot
  // change: those of every block of the cause layout ahead of the first
  // block that read may move to the muted section. A model only moves away,
  // never in, and a model under a cause line never moves, so these blocks
  // keep their order, their lines and their place whatever the read says.
  function modelsSettledCount(groups, ctx) {
    var n = 0;
    var blocks = modelsCauseLayout(groups);
    for (var i = 0; i < blocks.length; i++) {
      if (blocks[i].groups.every(function (group) { return modelsGroupMayCollapse(group, ctx); })) { break; }
      n += blocks[i].groups.length;
    }
    return n;
  }

  // The models as one list beside the picked model's pane: the models
  // still in use in the view's order, each cause line over the first model
  // it names, then the rest under one muted label. A model is in one place
  // or the other, whole. A `held` list is the settled part of one the
  // seven-day read has not answered for: it ends in a loading entry, so
  // that nothing drawn moves when the rest lands. Beside the list the pane
  // shows the picked model's heading over the loading form; stacked, the
  // rest lands above the pane, so the pane is hidden while held
  // (dash_list_pane.css) and the list's loading entry stands for the wait.
  function modelsListSection(groups, ctx, held) {
    var kept = [];
    var unused = [];
    groups.forEach(function (group) {
      (modelsGroupIsUnused(group, ctx) ? unused : kept).push(group);
    });
    var placed = modelsCauseLeads(kept, ctx);
    if (held) { placed.order = placed.order.slice(0, modelsSettledCount(groups, ctx)); }
    if (unused.length) { placed.leads[unused[0].key] = [modelsUnusedLabel()]; }
    var wrap = markRefreshUnit(document.createElement('div'), 'models-lanes');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead('Model lanes', modelsHint(ctx.startText)));
    wrap.appendChild(listPane({
      id: 'models-lanes',
      label: 'Models',
      items: placed.order.concat(unused),
      itemKey: function (group) { return group.key; },
      itemLabel: function (group) { return group.key; },
      selectedKey: getPicked('models-lanes'),
      buildRow: function (group) { return modelsListRow(group, ctx); },
      buildTitle: modelsUpstream,
      buildPane: function (group) {
        return modelsPane(group, ctx, rowDomId('models-lanes', group.key));
      },
      itemLead: function (group) { return placed.leads[group.key] || []; },
      itemClass: function (group) { return unused.indexOf(group) >= 0 ? 'models-item--unused' : null; },
      held: held ? skeletonCard() : null
    }));
    return wrap;
  }

  // The models in use in list order, and the cause lines each model opens
  // its block with: { order: [group], leads: { model key: [cause line] } }.
  function modelsCauseLeads(groups, ctx) {
    var lanes = [];
    groups.forEach(function (group) { lanes = lanes.concat(group.lanes); });
    var causes = Object.create(null);
    modelsCauseGroups(lanes).forEach(function (c) { if (c.key !== null) { causes[c.key] = c; } });
    var out = { order: [], leads: Object.create(null) };
    modelsCauseLayout(groups).forEach(function (block) {
      if (block.keys.length) {
        out.leads[block.groups[0].key] = block.keys.map(function (key) {
          return modelsCauseLine(causes[key], ctx);
        });
      }
      out.order = out.order.concat(block.groups);
    });
    return out;
  }

  function modelsUnusedLabel() {
    var label = document.createElement('h3');
    label.id = 'models-unused';
    label.className = 'models-unused-label';
    label.textContent = 'No request in the last 7 days';
    return label;
  }

  // One model's list item: its upstream id, its state, and its second line.
  function modelsListRow(group, ctx) {
    return {
      name: modelsUpstream(group),
      side: modelsGroupState(group, ctx),
      sub: modelsListSub(group)
    };
  }

  // The lane count, and at the line's end whether a learned or user-set rule
  // restricts any capability of any lane, apart from the state above it.
  function modelsListSub(group) {
    var n = group.lanes.length;
    var line = document.createElement('span');
    line.className = 'models-sub';
    line.appendChild(attentionText('span', 'models-sub-lanes', n + phrase(n, ' lane', ' lanes')));
    if (group.lanes.some(modelsIsRestricted)) {
      line.appendChild(attentionText('span', 'models-restrictions', 'Restrictions'));
    }
    return line;
  }

  // The panel decides it: a cell whose nicknames differ carries no single
  // action to read it from.
  function modelsIsRestricted(row) {
    return row.capabilities.some(function (cell) { return cell.restricted === true; });
  }

  function modelsUpstream(group) {
    return modelsBreakable('span', 'models-upstream', group.key, MODELS_ID_BREAKS);
  }

  function modelsHint(startText) {
    var hint = 'Changed in transit since daemon start';
    return startText ? hint + ', ' + startText : hint;
  }

  // When the daemon started, on the page's one clock against the panel's
  // own day; null with no start to read.
  function modelsStartText(startedMs, nowMs) {
    var at = Number(startedMs);
    if (startedMs === null || startedMs === undefined || !isClockInstant(at)) { return null; }
    return clockText(at, nowMs);
  }

  // The fields every row must carry before any of it is drawn. Transit
  // counts are summed per model, so a count that is not a whole number, or
  // a changed count past its checked one, fails the section rather than
  // draw a smaller figure.
  function modelsCheckRow(row) {
    if (!isPlainObject(row) || typeof row.lane !== 'string' || typeof row.provider !== 'string' ||
        typeof row.upstream !== 'string' || row.upstream === '' ||
        !Array.isArray(row.nicknames) || typeof row.state !== 'string' ||
        !Array.isArray(row.refusals) || !Array.isArray(row.capabilities) ||
        !isPlainObject(row.transit) || !Array.isArray(row.transit.top_paths) ||
        !modelsIsCount(row.transit.checked) || !modelsIsCount(row.transit.changed) ||
        row.transit.changed > row.transit.checked) {
      throw new Error('models payload carries a malformed row');
    }
  }

  function modelsIsCount(n) {
    return Number.isSafeInteger(n) && n >= 0;
  }

  // How bad a lane state is, as admission ranks refusals (routectl-core's
  // EligibilityReason priority, with breaker_retrying just under
  // breaker_open). A token this build does not know ranks worst, so a new
  // failure never reads as ok.
  var MODELS_STATE_RANK = {
    ok: 0,
    rate_limited: 1,
    breaker_retrying: 2,
    breaker_open: 3,
    account_parked: 4,
    credential_unusable: 5
  };
  var MODELS_UNKNOWN_RANK = 6;

  function modelsStateRank(state) {
    return Object.prototype.hasOwnProperty.call(MODELS_STATE_RANK, state) ?
      MODELS_STATE_RANK[state] : MODELS_UNKNOWN_RANK;
  }

  function modelsByLane(a, b) {
    return a.lane < b.lane ? -1 : (a.lane > b.lane ? 1 : 0);
  }

  // Worst state first, then by lane.
  function modelsByRank(a, b) {
    return (modelsStateRank(b.state) - modelsStateRank(a.state)) || modelsByLane(a, b);
  }

  // The lanes grouped by their exact upstream model id: [{ key, lanes, rank }],
  // lanes by lane, models worst state first and then by upstream.
  function modelsGroups(rows) {
    var groups = [];
    var byKey = Object.create(null);
    rows.forEach(function (row) {
      if (!byKey[row.upstream]) {
        byKey[row.upstream] = { key: row.upstream, lanes: [], rank: 0 };
        groups.push(byKey[row.upstream]);
      }
      var group = byKey[row.upstream];
      group.lanes.push(row);
      group.rank = Math.max(group.rank, modelsStateRank(row.state));
    });
    groups.forEach(function (group) { group.lanes.sort(modelsByLane); });
    return groups.sort(function (a, b) {
      return (b.rank - a.rank) || (a.key < b.key ? -1 : (a.key > b.key ? 1 : 0));
    });
  }

  // The states other than ok the model's lanes hold, worst first (tokens of
  // one rank by token), each with its lanes: [{ state, rows }].
  function modelsStateCounts(group) {
    var counts = [];
    var byState = Object.create(null);
    group.lanes.forEach(function (row) {
      if (row.state === 'ok') { return; }
      if (!byState[row.state]) {
        byState[row.state] = { state: row.state, rows: [] };
        counts.push(byState[row.state]);
      }
      byState[row.state].rows.push(row);
    });
    return counts.sort(function (a, b) {
      return (modelsStateRank(b.state) - modelsStateRank(a.state)) ||
        (a.state < b.state ? -1 : (a.state > b.state ? 1 : 0));
    });
  }

  function modelsIsProblem(row) {
    return row.state !== 'ok' || typeof row.cause_key === 'string';
  }

  // The attention items by key, or null when the list carries nothing
  // renderable.
  function modelsAttentionItems(rec) {
    if (stateCard(rec)) { return null; }
    try {
      if (!Array.isArray(rec.data.items)) { throw new Error('attention payload carries no item list'); }
      var items = rec.data.items.filter(isPlainObject);
      markRenderAttempt(rec.name);
      return items;
    } catch (e) {
      recordRenderFault(rec.name);
      return null;
    }
  }

  // The nicknames the seven-day per-model read saw a request for, or null
  // while that read holds no answer. The answer a failed refresh kept still
  // decides the fold: dropping it would unfold every collapsed model, replace
  // their rows and lose what the operator had open.
  function modelsUsedNicknames(rec) {
    var view = queryViewOf(rec.name);
    if (!view) { return null; }
    var used = Object.create(null);
    view.groups.forEach(function (g) {
      if (num0(g.metrics.requests) > 0) { used[g.label] = true; }
    });
    markRenderAttempt(rec.name);
    return used;
  }

  // A lane would collapse when the seven-day read holds an answer and none
  // of its nicknames carried a request in it. A problem, or a problem that
  // cleared recently, always stays.
  function modelsIsUnused(row, ctx) {
    if (!ctx.used || !modelsMayCollapse(row, ctx)) { return false; }
    return !row.nicknames.some(function (n) { return !!ctx.used[n]; });
  }

  // Whether the seven-day read could collapse the lane, whatever it says.
  function modelsMayCollapse(row, ctx) {
    return !modelsIsProblem(row) && !modelsRecovered(row, ctx.items);
  }

  function modelsGroupMayCollapse(group, ctx) {
    return group.lanes.every(function (row) { return modelsMayCollapse(row, ctx); });
  }

  // A model collapses only when every one of its lanes would.
  function modelsGroupIsUnused(group, ctx) {
    return group.lanes.every(function (row) { return modelsIsUnused(row, ctx); });
  }

  // The runtime state keys a lane's targets can carry: a nickname, or a
  // pool seat's `nickname#member` (nicknames never contain the separator).
  function modelsStateKeys(row) {
    var keys = [];
    row.nicknames.forEach(function (n) {
      keys.push(String(n));
      keys.push(n + '#' + row.provider);
    });
    return keys;
  }

  // The most recent recovered attention item that named this lane: one whose
  // `targets` list one of its routes, a route item about one of its routes,
  // or the credential item of its account. Null when none did, or while the
  // list is not available.
  function modelsRecovered(row, items) {
    if (!items) { return null; }
    var keys = modelsStateKeys(row);
    var found = null;
    items.forEach(function (item) {
      if (item.state !== 'recovered' || !modelsItemNames(item, row, keys)) { return; }
      if (!found || num0(item.recovered_at_ms) > num0(found.recovered_at_ms)) { found = item; }
    });
    return found;
  }

  var MODELS_ACCOUNT_KINDS = ['account_unusable', 'account_parked'];

  function modelsItemNames(item, row, keys) {
    if (Array.isArray(item.targets)) {
      return item.targets.some(function (t) { return keys.indexOf(t) >= 0; });
    }
    if (item.kind === 'route_circuit_open') { return keys.indexOf(item.subject) >= 0; }
    return MODELS_ACCOUNT_KINDS.indexOf(item.kind) >= 0 && typeof row.account === 'string' &&
      item.account === row.account;
  }

  // The active item listed under `key`, or null.
  function modelsCauseItem(key, items) {
    if (!items) { return null; }
    for (var i = 0; i < items.length; i++) {
      if (items[i].key === key && items[i].state !== 'recovered') { return items[i]; }
    }
    return null;
  }

  // Lanes in the order given, each cause's lanes gathered under its first
  // lane's position: [{ key, rows }] with key null for a lane no item names.
  function modelsCauseGroups(rows) {
    var groups = [];
    var byKey = Object.create(null);
    rows.forEach(function (row) {
      var key = typeof row.cause_key === 'string' ? row.cause_key : null;
      if (key === null) { groups.push({ key: null, rows: [row] }); return; }
      if (!byKey[key]) {
        byKey[key] = { key: key, rows: [] };
        groups.push(byKey[key]);
      }
      byKey[key].rows.push(row);
    });
    return groups;
  }

  // The distinct cause keys of a model's lanes, its worst lane's first.
  function modelsGroupCauseKeys(group) {
    var keys = [];
    group.lanes.slice().sort(modelsByRank).forEach(function (row) {
      if (typeof row.cause_key === 'string' && keys.indexOf(row.cause_key) < 0) {
        keys.push(row.cause_key);
      }
    });
    return keys;
  }

  // The models in their order, each gathered under the cause of its worst
  // named lane: [{ keys, groups }]. A model opens a block at its place
  // unless that cause already has a line, and a block draws a line for each
  // cause its models name that no earlier block drew. So each cause draws
  // one line, before the first model it affects, and a model whose lanes
  // carry two causes sits under the first.
  function modelsCauseLayout(groups) {
    var blocks = [];
    var blockOf = Object.create(null);
    groups.forEach(function (group) {
      var keys = modelsGroupCauseKeys(group);
      var block = keys.length ? blockOf[keys[0]] : undefined;
      if (!block) {
        block = { keys: [], groups: [] };
        blocks.push(block);
      }
      block.groups.push(group);
      keys.forEach(function (key) {
        if (!blockOf[key]) { blockOf[key] = block; block.keys.push(key); }
      });
    });
    return blocks;
  }

  // Where an upstream id and a field path may move to a new line: after a
  // dot or a colon in an id (`us.anthropic.claude-sonnet-4-5-20250929-v1:0`),
  // after a slash or an underscore in a path, never after a hyphen. The
  // slash is built from its char code: page.rs rejects a quoted literal
  // starting with one.
  var MODELS_ID_BREAKS = '.:';
  var MODELS_PATH_BREAKS = '_' + String.fromCharCode(47);

  // The longest last piece that is not given a line of its own: a shorter
  // one (the `0` of `...-v1:0`) stays joined to the piece before it.
  var MODELS_SHORT_TAIL = 3;

  // `text` cut after each character of `breaks` that ends a named run, so a
  // run of them stays with the piece before it, and never before a short
  // last piece.
  function modelsBreakPieces(text, breaks) {
    var pieces = [];
    var piece = '';
    var named = false;
    for (var i = 0; i < text.length; i++) {
      var ch = text.charAt(i);
      piece += ch;
      if (breaks.indexOf(ch) < 0) {
        named = true;
      } else if (named && i + 1 < text.length && breaks.indexOf(text.charAt(i + 1)) < 0) {
        pieces.push(piece);
        piece = '';
        named = false;
      }
    }
    if (piece !== '') { pieces.push(piece); }
    var last = pieces.length - 1;
    if (last > 0 && pieces[last].length <= MODELS_SHORT_TAIL) {
      return pieces.slice(0, last - 1).concat([pieces[last - 1] + pieces[last]]);
    }
    return pieces;
  }

  // `text` in a `tag` of class `cls`, each piece unbreakable with a break
  // opportunity between pieces; the text is one string, so a copy of it is
  // `text` exactly.
  function modelsBreakable(tag, cls, text, breaks) {
    var node = document.createElement(tag);
    node.className = cls;
    modelsBreakPieces(String(text), breaks).forEach(function (piece, i) {
      if (i > 0) { node.appendChild(document.createElement('wbr')); }
      node.appendChild(attentionText('span', 'models-piece', piece));
    });
    return node;
  }

  // A correction no single command makes is an instruction in words, so it
  // is plain text inside the cause line, never a code element offered for
  // copying.
  function modelsCauseRemediation(text) {
    var wrap = document.createElement('span');
    wrap.className = 'models-cause-remediation';
    wrap.appendChild(attentionText('span', 'models-cause-label', 'Fix'));
    wrap.appendChild(attentionText('span', 'models-cause-remediation-text', text));
    return wrap;
  }

  // One line over the models a cause names, an entry of the list but not
  // an item to pick: the attention item's subject, how many lanes it names,
  // its own words and what fixes it (the command to copy, or the correction
  // in words), or the bare key while the list is not available.
  function modelsCauseLine(group, ctx) {
    var line = document.createElement('div');
    line.id = 'models-cause-' + idKey(group.key);
    line.className = 'models-cause';
    var item = modelsCauseItem(group.key, ctx.items);
    var count = group.rows.length + phrase(group.rows.length, ' lane', ' lanes');
    if (item) { line.appendChild(attentionSubject('models-cause-subject', item)); }
    line.appendChild(attentionText('span', 'models-cause-count', count));
    if (item) {
      line.appendChild(attentionText('span', 'models-cause-text', item.cause));
      if (item.fix) { line.appendChild(copyableCode('models-cause-fix', item.fix)); }
      if (item.remediation) { line.appendChild(modelsCauseRemediation(item.remediation)); }
    } else {
      line.appendChild(attentionText('span', 'models-cause-text',
        ctx.items ? 'listed under ' + group.key : 'cause not available - ' + group.key));
    }
    return line;
  }

  // `ok` (with how long ago a lane's problem cleared), or one line per state
  // that is not ok, worst first: how many lanes hold it, and its words. A
  // cause line names each lane an attention item lists; a lane no item
  // lists is named here, under its state's line, with how long it has held
  // it. A state on one listed lane keeps that duration on its line.
  function modelsGroupState(group, ctx) {
    var counts = modelsStateCounts(group);
    if (!counts.length) { return modelsOkState(group.lanes, ctx); }
    var wrap = document.createElement('span');
    wrap.className = 'models-state-counts';
    counts.forEach(function (entry) {
      var unlisted = entry.rows.filter(function (row) { return typeof row.cause_key !== 'string'; });
      var line = document.createElement('span');
      line.className = 'models-state models-state-count';
      line.appendChild(attentionText('span', 'models-state-n', String(entry.rows.length)));
      line.appendChild(document.createTextNode(' '));
      line.appendChild(modelsCountedState(entry.state));
      if (entry.rows.length === 1 && !unlisted.length) {
        modelsAppendSince(line, modelsSinceText(entry.rows[0], ctx));
      }
      wrap.appendChild(line);
      unlisted.forEach(function (row) { wrap.appendChild(modelsUnlistedLane(row, ctx)); });
    });
    return wrap;
  }

  // A state after its lane count reads on as one phrase (`2 retrying`):
  // its label with the first letter lower-cased, the pill's color and
  // tooltip kept.
  function modelsCountedState(state) {
    var pill = tokLabeled('elig', 'elig', state);
    var text = pill.textContent;
    pill.textContent = text.charAt(0).toLowerCase() + text.slice(1);
    return pill;
  }

  function modelsAppendSince(line, since) {
    if (!since) { return; }
    line.appendChild(document.createTextNode(' '));
    line.appendChild(attentionText('span', 'models-since', since));
  }

  // A lane no cause line names: its entry, and how long its state has held.
  function modelsUnlistedLane(row, ctx) {
    var line = document.createElement('span');
    line.className = 'models-state models-state-lane';
    line.appendChild(namedText('span', 'models-lane-name', row.provider));
    modelsAppendSince(line, modelsSinceText(row, ctx));
    return line;
  }

  // `ok`, and how long ago the latest cleared problem among `lanes` cleared.
  function modelsOkState(lanes, ctx) {
    var wrap = document.createElement('span');
    wrap.className = 'models-state';
    wrap.appendChild(attentionText('span', 'models-ok', 'OK'));
    var latest = null;
    lanes.forEach(function (row) {
      var item = modelsIsProblem(row) ? null : modelsRecovered(row, ctx.items);
      if (item && (!latest || num0(item.recovered_at_ms) > num0(latest.recovered_at_ms))) { latest = item; }
    });
    if (latest) {
      wrap.appendChild(attentionText('span', 'models-recovered',
        recoveredText(latest.recovered_at_ms, ctx.nowMs)));
    }
    return wrap;
  }

  // The pane under the model id: its lane count, then one block per lane,
  // so every model draws its lanes the same way. Two lanes on one key would
  // share an id, so that throws and the section draws its card.
  function modelsPane(group, ctx, rid) {
    checkRowKeys(rid, group.lanes.map(function (row) { return { row: row, key: row.lane }; }));
    var n = group.lanes.length;
    var wrap = document.createElement('div');
    wrap.className = 'models-pane';
    wrap.appendChild(attentionText('p', 'models-pane-sub', n + phrase(n, ' lane', ' lanes')));
    var lanes = document.createElement('div');
    lanes.className = 'models-lanes';
    group.lanes.forEach(function (row) {
      lanes.appendChild(modelsLaneBlock(row, ctx, rid + '-lane-' + idKey(row.lane), n === 1));
    });
    wrap.appendChild(lanes);
    return wrap;
  }

  // One lane: its provider entry in the first column, its rows beside it.
  function modelsLaneBlock(row, ctx, id, isOnly) {
    var block = document.createElement('div');
    block.id = id;
    block.className = 'models-lane';
    block.appendChild(namedText('h4', 'models-lane-head', row.provider));
    var rows = document.createElement('div');
    rows.className = 'models-lane-rows';
    modelsLaneRows(row, ctx, isOnly).forEach(function (line) { rows.appendChild(line); });
    block.appendChild(rows);
    return block;
  }

  // One thing per row: the state (left out on a model's only lane, whose
  // list item shows it), a nickname per row, the account, the transit count
  // over one changed path per row, and every capability with a result, one
  // per row, with at most one note under its value. The capabilities with
  // no result yet are one counted line under them. A learned refusal is a
  // capability row like the others, marked.
  function modelsLaneRows(row, ctx, isOnly) {
    var out = isOnly ? [] : [modelsRow('State', modelsStateCell(row, ctx))];
    row.nicknames.forEach(function (nickname, i) {
      out.push(modelsRow(i === 0 ? 'Model' : '', modelsNicknameLink(row, nickname)));
    });
    if (!modelsUsesOwnKey(row)) { out.push(modelsRow('Account', modelsAccountText(row))); }
    out.push(modelsGroupHead('Changed in transit', modelsTransitCell(row.transit)));
    row.transit.top_paths.forEach(function (p) { out.push(modelsPathRow(p)); });
    var unseen = row.capabilities.filter(modelsIsUnseen);
    out.push(modelsGroupHead('Capabilities',
      row.capabilities.length ? null : modelsAbsent('none')));
    row.capabilities.forEach(function (cell) {
      if (modelsIsUnseen(cell)) { return; }
      var line = modelsCapabilityRow(cell, modelsRefusalOf(row, cell), ctx.isLearningOff);
      var note = modelsCapNote(cell, ctx.isLearningOff);
      if (note) { modelsAddNote(line, note); }
      out.push(line);
    });
    if (unseen.length) { out.push(modelsUnseenRow(unseen)); }
    return out;
  }

  // The lane's learned refusal of `cell`'s capability, or null.
  function modelsRefusalOf(row, cell) {
    return row.refusals.filter(function (r) { return r.capability === cell.capability; })[0] || null;
  }

  // The verdict of a capability no request has shown a result for yet.
  var MODELS_UNSEEN_VERDICT = 'unknown';

  function modelsIsUnseen(cell) {
    return cell.verdict === MODELS_UNSEEN_VERDICT;
  }

  // "7 not yet seen" in the capability column, its value cell empty; the
  // capabilities it stands for, by key, in its tooltip.
  function modelsUnseenRow(cells) {
    var row = document.createElement('div');
    row.className = 'models-row models-unseen';
    row.title = cells.map(function (cell) { return String(cell.capability); }).join('\n');
    row.appendChild(attentionText('span', 'models-row-name models-unseen-text',
      cells.length + ' ' + MODELS_VERDICT_WORDS[MODELS_UNSEEN_VERDICT].toLowerCase()));
    row.appendChild(modelsRowValue('models-row-value', null));
    return row;
  }

  // A row: its name in the name column, one value in the value column.
  function modelsRow(name, value) {
    var line = document.createElement('div');
    line.className = 'models-row';
    line.appendChild(attentionText('span', 'models-row-name', name));
    line.appendChild(modelsRowValue('models-row-value', value));
    return line;
  }

  // A qualifier of `line`'s value, drawn directly under it. The space draws
  // nothing in the grid; it keeps the value and the note apart for a screen
  // reader and a copy.
  function modelsAddNote(line, text) {
    line.classList.add('models-row--noted');
    line.appendChild(document.createTextNode(' '));
    line.appendChild(attentionText('span', 'models-note', text));
  }

  function modelsRowValue(cls, value) {
    var cell = document.createElement('span');
    cell.className = cls;
    if (value instanceof Node) { cell.appendChild(value); } else if (value !== null) { cell.textContent = value; }
    return cell;
  }

  // The heading of the rows under it, with a count (or a dash) in the value
  // column where it has one.
  function modelsGroupHead(name, value) {
    var line = document.createElement('div');
    line.className = 'models-row models-row--head';
    line.appendChild(attentionText('h5', 'models-row-name', name));
    line.appendChild(modelsRowValue('models-row-value models-row-value--count', value));
    return line;
  }

  // A link to Traffic narrowed to `nickname` on this lane's provider entry.
  // The address goes through the page's own codec and, once followed,
  // through its closed-set check like any other link. Models has no range
  // of its own: from Today, which is empty on most mornings, the link opens
  // the seven days the fold reads; any other range the operator picked is
  // kept.
  function modelsNicknameLink(row, nickname) {
    var state = currentViewState();
    state.view = 'traffic';
    state.scope = row.provider;
    state.model = String(nickname);
    if (state.range === 'today') { state.range = modelsFoldRange(); }
    var a = document.createElement('a');
    a.className = 'models-link';
    a.appendChild(cfgName(nickname));
    a.setAttribute('href', formatViewHash(state));
    a.title = 'Traffic for ' + nickname + ' on ' + row.provider;
    setAction(a, 'traffic-link', null);
    return a;
  }

  // The range the seven-day per-model read asks for.
  function modelsFoldRange() {
    return shapeAt(QUERY_MODELS_SOURCE, {}).window;
  }

  // A lane on its provider entry's own key: the account would only repeat
  // the entry the lane block is titled with.
  function modelsUsesOwnKey(row) {
    return typeof row.account === 'string' && row.account === '#' + row.provider;
  }

  function modelsAccountText(row) {
    if (typeof row.account !== 'string') { return 'client credential'; }
    return cfgName(typeof row.login_label === 'string' ? row.login_label : row.account);
  }

  // The lane's raw state with how long it has held, and, on a lane whose
  // problem has cleared, how long ago it did. A lane under a cause line that
  // carries the attention item's words leaves the duration to that line,
  // which already says it.
  function modelsStateCell(row, ctx) {
    if (row.state === 'ok') { return modelsOkState([row], ctx); }
    var wrap = document.createElement('span');
    wrap.className = 'models-state';
    wrap.appendChild(tokLabeled('elig', 'elig', row.state));
    var since = modelsSinceText(row, ctx);
    if (since) { wrap.appendChild(attentionText('span', 'models-since', since)); }
    return wrap;
  }

  // `for <span>` since the lane's problem began, or null when its cause
  // line says it or the start is not known.
  function modelsSinceText(row, ctx) {
    if (typeof row.cause_key === 'string' && modelsCauseItem(row.cause_key, ctx.items)) { return null; }
    var at = Number(row.since_ms);
    if (row.since_ms === null || row.since_ms === undefined || !isFinite(at) || !isFinite(ctx.nowMs)) {
      return null;
    }
    return 'for ' + spanText(Math.max(0, ctx.nowMs - at));
  }

  // An absent value as a faint dash, its word kept for a screen reader.
  // The wrapper is positioned so the visually hidden word stays inside a
  // pane that scrolls instead of widening the page.
  function modelsAbsent(word) {
    var span = markValue(document.createElement('span'), word);
    span.className = 'models-absent mag-zero';
    var dash = document.createElement('span');
    dash.setAttribute('aria-hidden', 'true');
    dash.textContent = '-';
    span.appendChild(dash);
    span.appendChild(srOnlyText(word));
    return span;
  }

  // Plain words for the verdict tokens the models panel sends whose words
  // differ from the token (routectl-core's verdicts plus the router's
  // panel-only display verdicts). Any other verdict token reads as itself
  // with its underscores spaced and its first letter capitalized. A
  // capability reads as the panel's label, or, on a cell without one, as its
  // key with its underscores spaced; the raw tokens stay first in the row's
  // tooltip.
  var MODELS_VERDICT_WORDS = {
    unknown: 'Not yet seen',
    verified: 'Works',
    broken: 'Refused',
    suspect: 'Maybe ignored',
    forced_supported: 'Supported by config',
    forced_unsupported: 'Unsupported by config',
    unrepresentable: 'Cannot be sent',
    mixed: 'Differs by nickname'
  };

  // A learned cell reads how strong its evidence is in place of its verdict
  // words. An evidence token not listed here, or one on a cell another tier
  // decides, reads the verdict words.
  var MODELS_LEARNED_LAYER = 'learned';
  var MODELS_EVIDENCE_WORDS = {
    pending: 'Suspected (1 observation)',
    advisory: 'Possibly ignored',
    authoritative: 'Refused',
    verified: 'Verified'
  };

  // The grades that route nothing: their row carries a note saying so,
  // and is not marked as a capability the lane cannot use.
  var MODELS_SUSPICIONS = ['pending', 'advisory'];
  var MODELS_ROUTING_NOTE = 'Does not affect routing';

  // The shipped seed's withhold is a default, not a provider's refusal, so it
  // never reads as one.
  var MODELS_SEED_LAYER = 'seed';
  var MODELS_SEED_WITHHOLD_VERDICT = 'broken';
  var MODELS_SEED_WITHHOLD_WORDS = 'Withheld by default';

  // A learned output ceiling with routing authority reads as the limit it
  // names. Whether the stored value meets the router's usable floor is the
  // panel's `ceiling_usable`, independent of the cell's action; the page
  // never judges a value itself.
  var MODELS_AUTHORITATIVE = 'authoritative';
  var MODELS_ROUTE_AWAY = 'route_away';
  var MODELS_ADJUST = 'adjust';
  var MODELS_UNUSABLE_LIMIT = 'Unusable limit';
  var MODELS_UNUSABLE_NOTE = 'May use fallback when a request sets a limit';

  function modelsSpacedToken(token) {
    return String(token).replace(/_/g, ' ');
  }

  function modelsSentence(text) {
    return text.charAt(0).toUpperCase() + text.slice(1);
  }

  function modelsVerdictWords(verdict) {
    var raw = String(verdict);
    return Object.prototype.hasOwnProperty.call(MODELS_VERDICT_WORDS, raw) ?
      MODELS_VERDICT_WORDS[raw] : modelsSentence(modelsSpacedToken(raw));
  }

  // The cell's evidence token when it is a learned cell's and has words here,
  // else null.
  function modelsEvidence(cell) {
    var token = cell.evidence;
    return cell.layer === MODELS_LEARNED_LAYER && typeof token === 'string' &&
      Object.prototype.hasOwnProperty.call(MODELS_EVIDENCE_WORDS, token) ? token : null;
  }

  function modelsIsSuspicion(cell) {
    return MODELS_SUSPICIONS.indexOf(modelsEvidence(cell)) >= 0;
  }

  // The cell's learned output ceiling as `{ tokens, isUsable }`, or null
  // when the cell names none or its evidence holds no routing authority.
  function modelsLimitOf(cell) {
    if (modelsEvidence(cell) !== MODELS_AUTHORITATIVE || !Number.isSafeInteger(cell.ceiling) ||
        typeof cell.ceiling_usable !== 'boolean') {
      return null;
    }
    return { tokens: cell.ceiling, isUsable: cell.ceiling_usable };
  }

  function modelsLimitWords(limit) {
    return limit.isUsable ? groupedDigits(limit.tokens) + ' tokens' : MODELS_UNUSABLE_LIMIT;
  }

  // What a higher limit meets, by the cell's action. `adjust` keeps the
  // target and lowers the limit before sending. `route_away` demotes the
  // target behind the chain's others without guaranteeing a request leaves
  // it. A limit due for a re-test reads its refusal note instead.
  function modelsLimitNote(limit, action) {
    if (action === MODELS_ADJUST && limit.isUsable) {
      return 'Higher limits are normally lowered to ' + groupedDigits(limit.tokens);
    }
    if (action !== MODELS_ROUTE_AWAY) { return null; }
    return limit.isUsable ? 'May use fallback above ' + groupedDigits(limit.tokens) : MODELS_UNUSABLE_NOTE;
  }

  // What a refusal does to a request that carries the capability, or that it
  // is due for a re-test, by the panel's `refusal_effect`. The router confirms
  // it; a value not listed here, or none, says nothing certain and gets no note.
  var MODELS_DUE = 'due';
  var MODELS_REFUSAL_NOTES = {
    removed: 'Normally removed before sending',
    changed: 'Normally changed before sending',
    may_move: 'May use fallback when requested',
    due: 'Due for a re-test'
  };

  function modelsRefusalNote(cell) {
    var effect = cell.refusal_effect;
    return modelsEvidence(cell) === MODELS_AUTHORITATIVE && typeof effect === 'string' &&
      Object.prototype.hasOwnProperty.call(MODELS_REFUSAL_NOTES, effect) ? MODELS_REFUSAL_NOTES[effect] : null;
  }

  // While learning is off, a cell the learned tier decides keeps showing
  // what is stored, and this note in place of any other says routing does
  // not use it. A cell another tier decides, or whose nicknames disagree
  // (no layer), is not the learned tier's and is never marked.
  var MODELS_STORED_NOTE = 'Stored, not in use';

  // A learned cell whose evidence has no force (a suspicion, or any learned
  // cell while learning is off) holds no routing opinion, and the shipped
  // seed is the only tier below the learned one, so a `withhold` served on
  // it is the seed's default. Its row then reads the default withhold, and
  // its note names the learned evidence and says it has no effect.
  var MODELS_WITHHOLD = 'withhold';
  var MODELS_DEFAULT_SUSPICION_NOTE = 'Learned suspicion does not affect routing';
  var MODELS_UNUSED_LEARNED_NOTES = {
    pending: 'Learned suspicion not in use',
    advisory: 'Learned suspicion not in use',
    authoritative: 'Learned refusal not in use',
    verified: 'Learned verification not in use'
  };

  function modelsIsDefaultWithhold(cell, isLearningOff) {
    return cell.layer === MODELS_LEARNED_LAYER && cell.action === MODELS_WITHHOLD &&
      (isLearningOff || modelsIsSuspicion(cell));
  }

  function modelsDefaultWithholdNote(cell, isLearningOff) {
    if (!isLearningOff) { return MODELS_DEFAULT_SUSPICION_NOTE; }
    var evidence = modelsEvidence(cell);
    return evidence ? MODELS_UNUSED_LEARNED_NOTES[evidence] : MODELS_STORED_NOTE;
  }

  // The one note a capability row carries, or null. A limit holds
  // routing authority and a suspicion holds none, so a cell is never both.
  function modelsCapNote(cell, isLearningOff) {
    if (modelsIsDefaultWithhold(cell, isLearningOff)) { return modelsDefaultWithholdNote(cell, isLearningOff); }
    if (isLearningOff && cell.layer === MODELS_LEARNED_LAYER) { return MODELS_STORED_NOTE; }
    if (modelsIsSuspicion(cell)) { return MODELS_ROUTING_NOTE; }
    var limit = modelsLimitOf(cell);
    return limit && cell.refusal_effect !== MODELS_DUE ?
      modelsLimitNote(limit, cell.action) : modelsRefusalNote(cell);
  }

  function modelsHasLabel(cell) {
    return typeof cell.label === 'string' && cell.label !== '';
  }

  function modelsCapName(cell) {
    return modelsHasLabel(cell) ? cell.label : modelsSpacedToken(cell.capability);
  }

  // Whether the row's name is the key itself rather than a plain label: no
  // label is served, or the served label is the key's own spaced form (a
  // key with no approved label, such as a beta flag).
  function modelsCapNameIsKey(cell) {
    return modelsCapName(cell) === modelsSpacedToken(cell.capability);
  }

  function modelsCellWords(cell, isLearningOff) {
    if (modelsIsDefaultWithhold(cell, isLearningOff)) { return MODELS_SEED_WITHHOLD_WORDS; }
    var limit = modelsLimitOf(cell);
    if (limit) { return modelsLimitWords(limit); }
    var evidence = modelsEvidence(cell);
    if (evidence) { return MODELS_EVIDENCE_WORDS[evidence]; }
    if (cell.layer === MODELS_SEED_LAYER && cell.verdict === MODELS_SEED_WITHHOLD_VERDICT) {
      return MODELS_SEED_WITHHOLD_WORDS;
    }
    return modelsVerdictWords(cell.verdict);
  }

  // One capability row in plain words, `title` its tooltip. A capability
  // the lane cannot use is marked, its words saying why. A name that is a
  // raw key, not a plain label, is set as code. The space between the cells
  // draws nothing in the grid; it keeps the two words apart for a screen
  // reader and a copy.
  function modelsCapRow(name, isKey, words, title, isUnsupported) {
    var row = document.createElement('div');
    row.className = 'models-row models-cap' + (isUnsupported ? ' models-cap--unsupported' : '');
    row.title = title;
    row.appendChild(attentionText(isKey ? 'code' : 'span', 'models-row-name models-cap-name', name));
    row.appendChild(document.createTextNode(' '));
    row.appendChild(attentionText('span', 'models-row-value models-cap-verdict', words));
    return row;
  }

  // How many of the responses the wire check sampled on the lane changed
  // in transit, or that it sampled none; the heading says what they count.
  function modelsTransitCell(transit) {
    var text = transit.checked > 0 ?
      String(transit.changed) + ' of ' + String(transit.checked) : 'no requests checked';
    var span = markValue(document.createElement('span'), text);
    span.className = 'models-transit' + (transit.checked > 0 ? '' : ' models-transit--none');
    span.textContent = text;
    return span;
  }

  // One changed field path, its count in the value column.
  function modelsPathRow(p) {
    var line = document.createElement('div');
    line.className = 'models-row models-path';
    var path = String(p.path);
    line.appendChild(modelsBreakable('code', 'models-row-name models-path-name',
      path === 'other' ? 'other fields' : (path === '' ? '(whole body)' : path),
      MODELS_PATH_BREAKS));
    line.appendChild(attentionText('span', 'models-row-value models-row-value--count models-path-count',
      String(num0(p.count))));
    return line;
  }

  // One capability cell: its capability and display words, the raw
  // tokens, routing action (left out when it is none), deciding tier,
  // evidence source and strength in its tooltip, and for a learned refusal
  // the value it applies. The bare key, the one to copy into
  // `force_supported`, leads the tooltip. A cell resolved as unsupported is
  // marked unless it is a suspicion, which routes nothing, or a limit, which
  // bounds the field rather than refusing it. A default withhold under
  // learned evidence with no force is marked and credited to the seed.
  var MODELS_NO_ACTION = 'none';

  function modelsCapabilityRow(cell, refusal, isLearningOff) {
    var isDefault = modelsIsDefaultWithhold(cell, isLearningOff);
    var decider = isDefault ? MODELS_SEED_LAYER : cell.layer;
    return modelsCapRow(modelsCapName(cell), modelsCapNameIsKey(cell), modelsCellWords(cell, isLearningOff),
      cell.capability + ' - ' + cell.verdict +
      (cell.action && cell.action !== MODELS_NO_ACTION ? ', ' + cell.action : '') +
      (decider ? ', decided by ' + decider : '') +
      (cell.source ? ', ' + cell.source + ' evidence' : '') +
      (typeof cell.evidence === 'string' ? ', evidence ' + cell.evidence : '') +
      (refusal ? ', value ' + (refusal.value || '-') : ''),
      isDefault || (cell.supported === false && !modelsIsSuspicion(cell) && !modelsLimitOf(cell)));
  }

  // ---- end view:models -------------------------------------------------
