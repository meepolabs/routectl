  // ---- view:models -----------------------------------------------------

  // The Models view: one row per upstream model, its lanes (one per
  // provider entry that sends it) inside the row's panel. The row rolls its
  // lanes up: how many lanes hold each state that is not ok, worst first;
  // how many lanes; changed-in-transit summed. Rows sort worst state first,
  // then by upstream. Lanes the needs-attention list names under one cause
  // sit under one cause line carrying that item's words, counted in lanes; a
  // lane whose problem has cleared shows how long ago, from the list's
  // recovered item that named it. Once the seven-day per-model read has
  // answered (live, or kept as stale), a model none of whose lanes' nicknames
  // carried a request collapses to one line. Every string is set as text.
  //
  // The attention list and the seven-day read are each guarded the way
  // acctPoolCounts guards health: either one missing costs its own facts
  // (the cause words, the collapse), never the rows and their raw state.
  // The Models badge and Doctor count the raw lanes, never these rows.

  function buildModels() {
    return viewSection('models', modelsSection, 'Model lanes');
  }

  // State leads so a narrow window still shows it before the table
  // scrolls.
  var MODELS_COLUMNS = [C('State'), R('Model'), N('Lanes'), C('Refuses'), C('Changed in transit')];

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
      items: modelsAttentionItems(SOURCES.attention),
      used: modelsUsedNicknames(SOURCES[QUERY_MODELS_SOURCE])
    };
    return modelsCard(modelsGroups(rows), ctx);
  }

  // The models in one card, as Traffic shows its table: the models still in
  // use in the table, the rest folded into one line under it. A model folds
  // whole or not at all, so no model is in both.
  function modelsCard(groups, ctx) {
    var kept = [];
    var unused = [];
    groups.forEach(function (group) {
      (modelsGroupIsUnused(group, ctx) ? unused : kept).push(group);
    });
    var widths = modelsColumnChars(groups);
    var body = document.createDocumentFragment();
    body.appendChild(modelsTable(mkTable('models-lanes', 'Model lanes', MODELS_COLUMNS,
      { expandable: true }), kept, ctx, widths));
    if (unused.length) { body.appendChild(modelsUnusedLine(unused, ctx, widths)); }
    return markRefreshUnit(card('Model lanes', modelsHint(ctx.startText), body), 'models-lanes');
  }

  function modelsHint(startText) {
    var hint = 'changed in transit since daemon start';
    return startText ? hint + ', ' + startText : hint;
  }

  // When the daemon started, as the 24-hour time, with its date only when
  // that is not the panel's own day; null with no start to read.
  function modelsStartText(startedMs, nowMs) {
    var at = Number(startedMs);
    if (startedMs === null || startedMs === undefined || !isFinite(at)) { return null; }
    var d = new Date(at);
    var clock = twoDigits(d.getHours()) + ':' + twoDigits(d.getMinutes());
    var today = isFinite(nowMs) ? new Date(nowMs) : null;
    var sameDay = today !== null && today.getFullYear() === d.getFullYear() &&
      today.getMonth() === d.getMonth() && today.getDate() === d.getDate();
    return sameDay ? clock : d.getDate() + ' ' + RESET_MONTHS[d.getMonth()] + ' ' + clock;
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
    if (!ctx.used || modelsIsProblem(row) || modelsRecovered(row, ctx.items)) { return false; }
    return !row.nicknames.some(function (n) { return !!ctx.used[n]; });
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

  // `text` cut after each character of `breaks` that ends a named run, so a
  // run of them stays with the piece before it.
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

  // The longest unbreakable run, in characters, of the Model column (a
  // piece of an upstream id, or a nickname) and of the Refuses column (a
  // capability word beside a verdict word) over every model of both tables,
  // so both tables size those columns alike and neither cuts a word.
  function modelsColumnChars(groups) {
    var widths = { model: 0, refuses: 0 };
    var longestWord = function (text) {
      return String(text).split(' ').reduce(function (n, w) { return Math.max(n, w.length); }, 0);
    };
    groups.forEach(function (group) {
      modelsBreakPieces(String(group.key), MODELS_ID_BREAKS).forEach(function (piece) {
        widths.model = Math.max(widths.model, piece.length);
      });
      if (group.lanes.length === 1) {
        group.lanes[0].nicknames.forEach(function (n) {
          widths.model = Math.max(widths.model, String(n).length);
        });
      }
      modelsGroupRefusals(group).forEach(function (refusal) {
        widths.refuses = Math.max(widths.refuses,
          longestWord(modelsSpacedToken(refusal.capability)) +
          longestWord(modelsVerdictWords(refusal.verdict)));
      });
    });
    return widths;
  }

  // One `col` per column, named for the column it sizes, ahead of the head.
  var MODELS_COL_CLASSES = ['models-col-toggle', 'models-col-state', 'models-col-model',
    'models-col-lanes', 'models-col-refuses', 'models-col-transit'];

  function modelsColumnSizes(tbl, widths) {
    var group = document.createElement('colgroup');
    MODELS_COL_CLASSES.forEach(function (cls) {
      var col = document.createElement('col');
      col.className = cls;
      group.appendChild(col);
    });
    tbl.t.insertBefore(group, tbl.t.querySelector('thead'));
    tbl.t.style.setProperty('--models-id-ch', String(widths.model));
    tbl.t.style.setProperty('--models-refuse-ch', String(widths.refuses));
  }

  // Fill `tbl` with one row per model and wrap it in its scroller. Two rows
  // on one model would share a row id, so that throws and the section draws
  // its card. Both tables carry one class and one set of column widths, so
  // their columns sit at one set of positions.
  function modelsTable(tbl, groups, ctx, widths) {
    checkRowKeys(tbl.id, groups.map(function (group) { return { row: group, key: group.key }; }));
    tbl.t.classList.add('models-table');
    modelsColumnSizes(tbl, widths);
    var lanes = [];
    groups.forEach(function (group) { lanes = lanes.concat(group.lanes); });
    var causes = Object.create(null);
    modelsCauseGroups(lanes).forEach(function (c) { if (c.key !== null) { causes[c.key] = c; } });
    modelsCauseLayout(groups).forEach(function (block) {
      block.keys.forEach(function (key) { tbl.tb.appendChild(modelsCauseLine(causes[key], ctx)); });
      block.groups.forEach(function (group) { modelsRow(tbl, group, ctx); });
    });
    return tableScroll(tbl);
  }

  // One line over the models a cause names: the attention item's subject,
  // how many lanes it names, its own words and the command that fixes it, or
  // the bare key while the list is not available.
  function modelsCauseLine(group, ctx) {
    var tr = document.createElement('tr');
    tr.id = 'models-cause-' + idKey(group.key);
    tr.className = 'models-cause-row';
    var cell = document.createElement('th');
    cell.scope = 'rowgroup';
    cell.colSpan = MODELS_COLUMNS.length + 1;
    var line = document.createElement('div');
    line.className = 'models-cause';
    var item = modelsCauseItem(group.key, ctx.items);
    var count = group.rows.length + phrase(group.rows.length, ' lane', ' lanes');
    if (item) { line.appendChild(attentionText('span', 'models-cause-subject', item.subject)); }
    line.appendChild(attentionText('span', 'models-cause-count', count));
    if (item) {
      line.appendChild(attentionText('span', 'models-cause-text', item.cause));
      if (item.fix) { line.appendChild(copyableCode('models-cause-fix', item.fix)); }
    } else {
      line.appendChild(attentionText('span', 'models-cause-text',
        ctx.items ? 'listed under ' + group.key : 'cause not available - ' + group.key));
    }
    cell.appendChild(line);
    tr.appendChild(cell);
    return tr;
  }

  function modelsRow(tbl, group, ctx) {
    var rid = rowDomId(tbl.id, group.key);
    xrow(tbl, group.key, [
      modelsGroupState(group, ctx),
      modelsTitle(group),
      group.lanes.length,
      modelsRefusals(modelsGroupRefusals(group)),
      modelsTransitCell(modelsTransitSum(group))
    ], modelsDetail(group, ctx, rid));
  }

  // The upstream id, as data. A model on one lane keeps its nickname links
  // on the row; a model on several has them on each lane inside.
  function modelsTitle(group) {
    var wrap = document.createElement('span');
    wrap.className = 'models-title';
    wrap.appendChild(modelsBreakable('span', 'models-upstream', group.key, MODELS_ID_BREAKS));
    if (group.lanes.length === 1) { wrap.appendChild(modelsNicknameLinks(group.lanes[0])); }
    return wrap;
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
      line.appendChild(tokLabeled('elig', 'elig', entry.state));
      if (entry.rows.length === 1 && !unlisted.length) {
        modelsAppendSince(line, modelsSinceText(entry.rows[0], ctx));
      }
      wrap.appendChild(line);
      unlisted.forEach(function (row) { wrap.appendChild(modelsUnlistedLane(row, ctx)); });
    });
    return wrap;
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
    line.appendChild(attentionText('span', 'models-lane-name', row.provider));
    modelsAppendSince(line, modelsSinceText(row, ctx));
    return line;
  }

  // `ok`, and how long ago the latest cleared problem among `lanes` cleared.
  function modelsOkState(lanes, ctx) {
    var wrap = document.createElement('span');
    wrap.className = 'models-state';
    wrap.appendChild(attentionText('span', 'models-ok', 'ok'));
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

  // The model's refusals, each capability and verdict once whichever lanes
  // learned it.
  function modelsGroupRefusals(group) {
    var seen = Object.create(null);
    var out = [];
    group.lanes.forEach(function (row) {
      row.refusals.forEach(function (refusal) {
        var key = JSON.stringify([String(refusal.capability), String(refusal.verdict)]);
        if (!seen[key]) { seen[key] = true; out.push(refusal); }
      });
    });
    return out;
  }

  // The model's transit counts, summed over its lanes.
  function modelsTransitSum(group) {
    var sum = { checked: 0, changed: 0 };
    group.lanes.forEach(function (row) {
      sum.checked += row.transit.checked;
      sum.changed += row.transit.changed;
    });
    if (!Number.isSafeInteger(sum.checked)) { throw new Error('models transit counts overflow'); }
    return sum;
  }

  // One block per lane, under its provider entry, so every opened model
  // draws its lanes the same way. Two lanes on one key would share an id,
  // so that throws and the section draws its card.
  function modelsDetail(group, ctx, rid) {
    checkRowKeys(rid, group.lanes.map(function (row) { return { row: row, key: row.lane }; }));
    var isOnly = group.lanes.length === 1;
    return {
      pairs: [],
      blocks: group.lanes.map(function (row) {
        var panel = detailPanel(modelsLaneDetail(row, ctx, isOnly));
        panel.id = rid + '-lane-' + idKey(row.lane);
        return { label: row.provider, node: panel, cls: 'models-lane' };
      })
    };
  }

  // One lane's pairs and lists. A model's only lane leaves out what its row
  // already shows (state, nicknames, refusals, transit); a pair with no
  // value (no refusal, nothing checked in transit) is left out.
  function modelsLaneDetail(row, ctx, isOnly) {
    var pairs = isOnly ? [] : [
      ['state', modelsStateCell(row, ctx)],
      ['model', modelsNicknameLinks(row)]
    ];
    if (!modelsUsesOwnKey(row)) { pairs.push(['account', modelsAccountText(row)]); }
    if (!isOnly && row.refusals.length) { pairs.push(['refuses', modelsRefusals(row.refusals)]); }
    if (!isOnly && row.transit.checked > 0) {
      pairs.push(['changed in transit', modelsTransitCell(row.transit)]);
    }
    return {
      pairs: pairs,
      blocks: [
        row.transit.top_paths.length ?
          { label: 'changed fields', node: modelsPaths(row.transit.top_paths) } : null,
        { label: 'capabilities', node: modelsCapabilities(row.capabilities) }
      ]
    };
  }

  // One link per nickname, each to Traffic narrowed to that nickname on this
  // lane's provider entry. The address goes through the page's own codec
  // and, once followed, through its closed-set check like any other link.
  // Models has no range of its own: from Today, which is empty on most
  // mornings, the link opens the seven days the fold reads; any other range
  // the operator picked is kept.
  function modelsNicknameLinks(row) {
    var wrap = document.createElement('span');
    wrap.className = 'models-names';
    row.nicknames.forEach(function (nickname) {
      var state = currentViewState();
      state.view = 'traffic';
      state.scope = row.provider;
      state.model = String(nickname);
      if (state.range === 'today') { state.range = modelsFoldRange(); }
      var a = document.createElement('a');
      a.className = 'models-link';
      a.textContent = String(nickname);
      a.setAttribute('href', formatViewHash(state));
      a.title = 'Traffic for ' + nickname + ' on ' + row.provider;
      setAction(a, 'traffic-link', null);
      wrap.appendChild(a);
    });
    return wrap;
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
    return typeof row.login_label === 'string' ? row.login_label : row.account;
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

  function modelsRefusals(refusals) {
    if (!refusals.length) { return modelsAbsent('none'); }
    var wrap = modelsCapList();
    refusals.forEach(function (refusal) { wrap.appendChild(modelsRefusalRow(refusal)); });
    return wrap;
  }

  // An absent value as a faint dash, its word kept for a screen reader.
  // The wrapper is positioned so the visually hidden word stays inside a
  // table that scrolls in its card instead of widening the page.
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
  // panel-only display verdicts). Any other token, and every capability
  // key, reads as itself with its underscores spaced; the raw tokens stay
  // first in the row's tooltip.
  var MODELS_VERDICT_WORDS = {
    unknown: 'not yet seen',
    verified: 'works',
    broken: 'refused',
    suspect: 'maybe ignored',
    forced_supported: 'supported by config',
    forced_unsupported: 'unsupported by config',
    unrepresentable: 'cannot be sent',
    mixed: 'differs by nickname'
  };

  function modelsSpacedToken(token) {
    return String(token).replace(/_/g, ' ');
  }

  function modelsVerdictWords(verdict) {
    var raw = String(verdict);
    return Object.prototype.hasOwnProperty.call(MODELS_VERDICT_WORDS, raw) ?
      MODELS_VERDICT_WORDS[raw] : modelsSpacedToken(raw);
  }

  // A list of capabilities, one per row: the capability in one column, its
  // verdict in the next.
  function modelsCapList() {
    var wrap = document.createElement('span');
    wrap.className = 'models-caps';
    return wrap;
  }

  // One capability row in plain words, `title` its tooltip. A capability
  // the lane cannot use is marked, its verdict words saying why. The space
  // between the cells draws nothing in the grid; it keeps the two words
  // apart for a screen reader and a copy.
  function modelsCapRow(capability, verdict, title, isUnsupported) {
    var row = document.createElement('span');
    row.className = 'models-cap' + (isUnsupported ? ' models-cap--unsupported' : '');
    row.title = title;
    row.appendChild(attentionText('code', 'models-cap-name', modelsSpacedToken(capability)));
    row.appendChild(document.createTextNode(' '));
    row.appendChild(attentionText('span', 'models-cap-verdict', modelsVerdictWords(verdict)));
    return row;
  }

  // The bare key, the one to copy into `force_supported`, leads the tooltip
  // with the verdict, routing action and learned value.
  function modelsRefusalRow(refusal) {
    return modelsCapRow(refusal.capability, refusal.verdict,
      refusal.capability + ' - ' + refusal.verdict + ', ' + refusal.action +
      ', value ' + (refusal.value || '-'), true);
  }

  // Exact counts beside the number of responses checked; the column or key
  // says what they count. A lane nothing was checked on reads "unmeasured"
  // (drawn as a faint dash), never zero.
  function modelsTransitText(transit) {
    if (transit.checked <= 0) { return 'unmeasured'; }
    return String(transit.changed) + ' of ' + String(transit.checked);
  }

  function modelsTransitCell(transit) {
    var text = modelsTransitText(transit);
    if (text === 'unmeasured') {
      var absent = modelsAbsent(text);
      absent.classList.add('models-transit');
      return absent;
    }
    var span = markValue(document.createElement('span'), text);
    span.className = 'models-transit';
    span.textContent = text;
    return span;
  }

  function modelsPaths(paths) {
    var wrap = document.createElement('span');
    wrap.className = 'models-paths';
    paths.forEach(function (p) {
      var line = document.createElement('span');
      line.className = 'models-path';
      var path = String(p.path);
      line.appendChild(modelsBreakable('code', 'models-path-name',
        path === 'other' ? 'other fields' : (path === '' ? '(whole body)' : path),
        MODELS_PATH_BREAKS));
      line.appendChild(attentionText('span', 'models-path-count', String(num0(p.count))));
      wrap.appendChild(line);
    });
    return wrap;
  }

  // The lane's capability cells, one row each in the order sent, a cell
  // with no result yet included: its capability and display verdict in
  // plain words, the raw tokens, tier and routing action (left out when it
  // is none) in its tooltip. A cell resolved as unsupported is marked.
  var MODELS_NO_ACTION = 'none';

  function modelsCapabilities(cells) {
    if (!cells.length) { return modelsAbsent('none'); }
    var wrap = modelsCapList();
    cells.forEach(function (cell) {
      wrap.appendChild(modelsCapRow(cell.capability, cell.verdict,
        cell.capability + ' - ' + cell.verdict +
        (cell.action && cell.action !== MODELS_NO_ACTION ? ', ' + cell.action : '') +
        (cell.layer ? ', decided by ' + cell.layer : '') +
        (cell.source ? ', ' + cell.source + ' evidence' : ''),
        cell.supported === false));
    });
    return wrap;
  }

  // The models with no request in the last seven days, as one line that
  // opens onto their rows.
  function modelsUnusedLine(groups, ctx, widths) {
    var summary = groups.length + phrase(groups.length, ' model', ' models') +
      ' with no request in the last 7 days';
    var det = buildExpander('models-unused', summary,
      modelsTable(mkTable('models-unused-models', 'Models with no request in the last 7 days',
        MODELS_COLUMNS, { expandable: true }), groups, ctx, widths));
    det.className = 'models-unused';
    return det;
  }
  // ---- end view:models -------------------------------------------------
