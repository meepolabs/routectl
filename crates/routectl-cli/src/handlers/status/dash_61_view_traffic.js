  // ---- view:traffic ----------------------------------------------------

  var GROUP_BY_TITLES = {
    model: 'By model',
    alias: 'By alias',
    provider: 'By provider',
    seat: 'By seat',
    client: 'By client'
  };

  // The client token of a request routectl did not recognize the sender of.
  var OTHER_CLIENT = 'other';

  // A group's name as the table shows it. An account reads as the server names
  // it, or as its key where it has no name. The server names a client by its
  // stored token; one this build does not know is shown as sent.
  function groupName(g) {
    if (g.display_name !== null) { return g.display_name; }
    if (selectedGroupBy !== 'client') { return g.label; }
    return ownWords(HARNESS_NAMES, g.label) || (g.label === OTHER_CLIENT ? 'Other' : g.label);
  }

  // The name, with the account key it stands for in the title.
  function groupCell(g) {
    if (g.display_name === null) { return groupName(g); }
    var name = document.createElement('span');
    name.textContent = groupName(g);
    name.title = g.label;
    return name;
  }

  // The height the group section last drew at, held while the section waits
  // for the answer to a new selection, so a loading section never collapses
  // and drops what sits under it. Zero until a table has been drawn.
  var trafficSectionPx = 0;

  var TRAFFIC_READ_FAILED = "Couldn't read traffic from routectl";
  var TRAFFIC_READ_TIMED_OUT = 'This range took too long to read; retrying. Try a shorter one';

  function trafficRetryingText() {
    return SOURCES[QUERY_SOURCE].code === 'query_timeout' ? TRAFFIC_READ_TIMED_OUT : null;
  }

  // Latency is read over every request that was sent while time to first token
  // (TTFT_POPULATION) is read over streamed successes only, so a failing
  // group's latency can sit under its time to first token.
  var LATENCY_POPULATION = 'over every request sent to a provider, failures included';

  var ERROR_RATE_METHOD = 'errors over successes plus errors; disconnected, cancelled and not sent requests are left out';

  var NOT_SENT_MEANING = 'the request was not sent to a provider: routectl held it back, refused it or could not prepare it';

  // What was served in the selected range: the scope strip and the grouping
  // picker, then one sortable table with a row per group.
  function buildTraffic() {
    var stack = tabStack();
    stack.appendChild(trafficControls());
    var section = viewSection(QUERY_SOURCE, buildTrafficGroups, GROUP_BY_TITLES[selectedGroupBy],
      TRAFFIC_READ_FAILED, trafficRetryingText());
    reserveTrafficHeight(section);
    stack.appendChild(section);
    return stack;
  }

  // The picker and the scope strip sit OUTSIDE the section boundary: a
  // selection whose query comes back unavailable or refused must stay
  // reversible, and the state card that replaces the content carries no
  // affordance.
  function trafficControls() {
    var controls = document.createDocumentFragment();
    if (hasQueryScope()) {
      controls.appendChild(scopeStrip('usage', null));
    }
    controls.appendChild(groupByStrip());
    return controls;
  }

  // Measured on the section the page shows now, before the rebuild replaces
  // it; only a drawn table on a shown pane counts, so a reserve never feeds
  // on itself. The height is held only from a table to the loading state
  // that follows it: a section that settles without a table (empty, a
  // failure) drops it, so a later selection does not reserve an old table.
  function reserveTrafficHeight(section) {
    var shown = el('body-traffic');
    var current = shown && shown.querySelector('[data-source="' + QUERY_SOURCE + '"]');
    var loading = SOURCES[QUERY_SOURCE].state === 'loading';
    if (current && current.offsetHeight > 0 && !current.querySelector('.skeleton')) {
      trafficSectionPx = current.querySelector('#traffic-groups') ? current.offsetHeight : 0;
    }
    if (loading && trafficSectionPx > 0) {
      section.style.minHeight = trafficSectionPx + 'px';
    }
  }

  function buildTrafficGroups(rec) {
    return safeSection(rec, buildTrafficLive);
  }

  // Groups with no request in the range are left out rather than listed as
  // rows of zeroes; the hint says how many, and is the section's only hint.
  // The builder order is busiest first, which is the order an unsorted
  // table keeps. The title sits above the card in every state, where the
  // host draws it over a loading or failure card.
  function buildTrafficLive() {
    var view = queryView();
    if (!view) { throw new Error('usage query payload is not live'); }
    var live = view.groups.filter(function (g) { return num0(g.metrics.requests) > 0; });
    if (num0(view.totals.requests) <= 0 || live.length === 0) {
      return trafficSection(null, trafficEmpty());
    }
    var ranked = live.slice().sort(function (a, b) {
      return num0(b.metrics.requests) - num0(a.metrics.requests);
    });
    var body = markRefreshUnit(document.createElement('div'), 'traffic-card');
    body.className = 'card';
    body.appendChild(tableScroll(trafficTable(ranked)));
    return trafficSection(trafficHint(ranked.length, view.groups.length - live.length), body);
  }

  function trafficSection(hint, body) {
    var wrap = document.createElement('div');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead(GROUP_BY_TITLES[selectedGroupBy], hint));
    wrap.appendChild(body);
    return wrap;
  }

  function trafficTable(groups) {
    var tbl = mkTable('traffic-groups', 'Traffic ' + GROUP_BY_TITLES[selectedGroupBy].toLowerCase(), [
      sortBy(groupColumn('Group'), 'group', groupName),
      sortBy(N('Requests'), 'requests', function (g) { return num0(g.metrics.requests); }),
      sortBy(titled(N(COST_LABEL), COST_METHOD), 'cost', function (g) { return estimatedCost(g.metrics); }),
      sortBy(titled(N('Error rate'), ERROR_RATE_METHOD), 'errors', function (g) { return errorRate(g.metrics); }),
      sortBy(N('Input'), 'input', function (g) { return num0(g.metrics.input_tokens); }),
      sortBy(N('Output'), 'output', function (g) { return num0(g.metrics.output_tokens); }),
      sortBy(N('Cache read'), 'cacheread', function (g) { return cacheReadTokens(g.metrics); }),
      sortBy(N('Cache write'), 'cachewrite', function (g) { return cacheWritten(g.metrics); }),
      sortBy(titled(N('Cache hit'), CACHE_HIT_METHOD), 'cache', function (g) { return g.metrics.cache_hit_pct; })
    ], { expandable: true, sortable: true, rowKey: function (g) { return g.label; } });
    fillRows(tbl, groups, function (g, key) { trafficRow(tbl, g, key); });
    return tbl;
  }

  // A client's name is a word; every other grouping's is an identifier the
  // operator copies.
  function groupColumn(label) {
    return selectedGroupBy === 'client' ? R(label) : K(label);
  }

  function titled(col, title) {
    col.title = title;
    return col;
  }

  function trafficRow(tbl, g, key) {
    var m = g.metrics;
    xrow(tbl, key, [
      groupCell(g),
      requestsFigure(m),
      estimatedCostFigure(m),
      errorRateFigure(m),
      magSpan(m.input_tokens),
      magSpan(m.output_tokens),
      magSpan(cacheReadTokens(m)),
      magSpan(cacheWritten(m)),
      cacheHitFigure(m.cache_hit_pct)
    ], {
      pairs: trafficPairs(m),
      blocks: [errorClassBlock(m), endedEarlyBlock(m, rowDomId(tbl.id, key)), aliasChainBlock(g),
        costSourcesBlock(m), missingPriceBlock(trafficMissingPrices(m))]
    }, null, groupName(g));
  }

  function trafficHint(shown, omitted) {
    if (omitted <= 0) { return null; }
    return omitted + (omitted === 1 ? ' group' : ' groups') + ' with no requests hidden';
  }

  function trafficEmpty() {
    return emptyCard('No requests in this window',
      'Nothing was routed ' + WINDOW_SPAN[selectedWindow] +
      '. Pick a wider window, or send a request through the proxy.');
  }

  // ---- traffic: row figures --------------------------------------------

  // Every request, then the ones the error rate leaves out.
  function requestsFigure(m) {
    var cell = document.createDocumentFragment();
    cell.appendChild(magSpan(m.requests));
    cell.appendChild(earlyEndingLines(m));
    return cell;
  }

  // The share of failures among the requests that succeeded or failed; null
  // when there were neither, which is not a rate of zero.
  function errorRate(m) {
    var errors = num0(m.errors);
    var settled = num0(m.ok) + errors;
    return settled > 0 ? errors / settled * 100 : null;
  }

  // One decimal, so a rate under one percent still reads as a rate; a rate
  // above zero that rounds to nothing says so rather than reading as zero.
  // A rate is a figure like the others in its row, never a state color: the
  // states live on Now and Doctor, each with its word.
  function errorRateFigure(m) {
    var rate = errorRate(m);
    if (rate === null) { return figure('-', null, null); }
    var text = rate > 0 && rate < 0.05 ? '<0.1' : rate.toFixed(1);
    return figure(rate === 0 ? '0' : text, '%', null);
  }

  // The billed cache-read tokens, summed per turn; null when no row in the
  // group reported a cache read, which is not a read of nothing.
  function cacheReadTokens(m) {
    return num0(m.cache_read_present) > 0 ? num0(m.cache_read_billed) : null;
  }

  function cacheHitFigure(pct) {
    var text = cacheHitText(pct);
    return text === '-' ? figure('-', null, null) : figure(text.slice(0, text.length - 1), '%', null);
  }

  // ---- traffic: the expanded row ---------------------------------------

  // Every percentile of both timings, each key carrying which requests it
  // is read over, and how much of the cache write had no reported lifetime
  // when any did. A pair with no value (a percentile never observed) is
  // left out.
  function trafficPairs(m) {
    var pairs = timingPairs('TTFT', TTFT_POPULATION, [m.ttft_p50_ms, m.ttft_p90_ms, m.ttft_p99_ms])
      .concat(timingPairs('Latency', LATENCY_POPULATION,
        [m.latency_p50_ms, m.latency_p90_ms, m.latency_p99_ms]));
    var unknown = unknownLifetimeText(m);
    if (unknown !== null) { pairs.push(['Cache write', unknown]); }
    return pairs;
  }

  var PERCENTILES = ['p50', 'p90', 'p99'];

  // One pair per observed percentile, keyed by the timing and the
  // percentile; the population is the key's hover and spoken text.
  function timingPairs(name, population, values) {
    var pairs = [];
    values.forEach(function (ms, i) {
      var text = msText(ms);
      if (text !== '-') { pairs.push([name + ' ' + PERCENTILES[i], text, population]); }
    });
    return pairs;
  }

  // One row per error class, most frequent first, ties by token, the count
  // in its own right-aligned column; null when nothing failed.
  function errorClassBlock(m) {
    var classes = m.errors_by_class;
    var tokens = Object.keys(classes).filter(function (k) { return num0(classes[k]) > 0; });
    if (!tokens.length) { return null; }
    tokens.sort(function (a, b) {
      return (num0(classes[b]) - num0(classes[a])) || (a < b ? -1 : (a > b ? 1 : 0));
    });
    var tally = tallyList();
    tokens.forEach(function (k) {
      tally.appendChild(tallyRow(capitalized(labelFor('class', k).label),
        countCell(humanCount(classes[k]))));
    });
    return { label: 'Errors', node: tally, cls: 'traffic-errors' };
  }

  // The requests the error rate leaves out, one entry per kind with any: its
  // name in an opened row, its word after a count, its count, what the name
  // means where it needs saying, and whether its line under a Requests figure
  // is in the failure color: a request that was not sent got no answer, and
  // may have no other sign on the page, so it comes first, next to the errors.
  // Disconnects before a model was picked are already part of the disconnect
  // count.
  function earlyEndings(m) {
    return [
      { name: 'Not sent', word: 'not sent', count: num0(m.not_sent_total), hint: NOT_SENT_MEANING, neg: true },
      { name: 'Client disconnected', word: 'disconnected', count: num0(m.client_disconnect_total) },
      { name: 'Cancelled', word: 'cancelled', count: num0(m.cancelled_total) }
    ].filter(function (kind) { return kind.count > 0; });
  }

  // One line per kind for under a Requests figure; empty when there were none.
  // With an `idPrefix` a line whose kind has a hint is a keyboard stop showing
  // it; without one every line is plain text, so a table of figures does not
  // gain a stop per row.
  function earlyEndingLines(m, idPrefix) {
    var lines = document.createDocumentFragment();
    earlyEndings(m).forEach(function (kind) {
      var line = document.createElement('span');
      line.className = 'ended-line' + (kind.neg ? ' neg' : '');
      var text = humanCount(kind.count) + ' ' + kind.word;
      line.append(idPrefix ? endingLabel(idPrefix, kind, text) : text);
      lines.appendChild(line);
    });
    return lines;
  }

  // `text` for `kind`, as a label with the kind's hint where it has one.
  function endingLabel(idPrefix, kind, text) {
    return kind.hint ? hintLabel(idPrefix + '-' + idKey(kind.name), text, kind.hint) : text;
  }

  function endedEarlyBlock(m, rowId) {
    var kinds = earlyEndings(m);
    if (!kinds.length) { return null; }
    var tally = tallyList();
    kinds.forEach(function (kind) {
      tally.appendChild(tallyRow(endingLabel(rowId, kind, kind.name),
        countCell(humanCount(kind.count))));
    });
    return { label: 'Not in error rate', node: tally, cls: 'traffic-ended' };
  }

  // The cost's dollars by the credential each request was served with, one row
  // per source present, `-` for one with no price; null when a configured
  // credential served everything, as the cost column then says it all.
  function costSourcesBlock(m) {
    var sources = m.credential_sources;
    var tokens = credentialSourceTokens(sources);
    if (tokens.every(function (token) { return token === CONFIGURED_SOURCE; })) { return null; }
    var tally = tallyList();
    tokens.forEach(function (token) {
      var dollars = dollarFigure(sources[token].estimated_cost_usd);
      dollars.classList.add('traffic-tally-value', 'traffic-tally-count');
      tally.appendChild(tallyRow(credentialSourceName(token), dollars));
    });
    return { label: 'Cost by credential', node: tally, cls: 'traffic-sources' };
  }

  // The sources present, the named ones in their listed order, then any other
  // in the server's.
  function credentialSourceTokens(sources) {
    var named = CREDENTIAL_SOURCES.map(function (pair) { return pair[0]; });
    var present = Object.keys(sources);
    return named.filter(function (token) { return present.indexOf(token) >= 0; })
      .concat(present.filter(function (token) { return named.indexOf(token) < 0; }));
  }

  function credentialSourceName(token) {
    var pair = CREDENTIAL_SOURCES.filter(function (p) { return p[0] === token; })[0];
    return pair ? pair[1] : token;
  }

  // Rows of a name and its value, the names in one column and the values
  // in the next, so every value of the list starts (or, for a count, ends)
  // at one x. A name is text, or a hintLabel where it needs explaining.
  function tallyList() {
    var list = document.createElement('div');
    list.className = 'traffic-tally';
    return list;
  }

  function tallyRow(name, value) {
    var row = document.createElement('div');
    row.className = 'traffic-tally-row';
    var nameEl = document.createElement('span');
    nameEl.className = 'traffic-tally-name';
    nameEl.append(name);
    row.appendChild(nameEl);
    row.appendChild(value || document.createElement('span'));
    return row;
  }

  function countCell(text) {
    var cell = document.createElement('span');
    cell.className = 'traffic-tally-value traffic-tally-count';
    cell.textContent = text;
    return cell;
  }

  function capitalized(text) {
    return text.charAt(0).toUpperCase() + text.slice(1);
  }

  // The written tokens with no reported lifetime and their share of the
  // write column's figure, or null when there are none.
  function unknownLifetimeText(m) {
    var written = cacheWritten(m);
    var unknown = num0(m.cache_write_unknown_tokens);
    if (written === null || written <= 0 || unknown <= 0) { return null; }
    return humanCount(unknown) + ' of unknown lifetime (' + shareText(unknown, written) + '%)';
  }

  // The missing prices the No price block lists: written tokens of unknown
  // lifetime are counted in the cost figure's hover instead, and no key
  // prices them.
  function trafficMissingPrices(m) {
    if (num0(m.cache_write_unknown_tokens) <= 0) { return m.missing_prices; }
    return m.missing_prices.filter(function (p) { return p.dimension !== UNKNOWN_LIFETIME_DIMENSION; });
  }

  // A whole-percent share; a part above zero that rounds to nothing reads
  // "<1", never a zero beside its own count.
  function shareText(part, whole) {
    var pct = num0(part) / whole * 100;
    return pct > 0 && Math.round(pct) === 0 ? '<1' : String(Math.round(pct));
  }

  // One group per model with no rate for some dimension: the model, then
  // one row per dimension in the order a price table lists them, then the
  // pricing table that would price them, read off the server's
  // configuration keys.
  function missingPriceBlock(prices) {
    if (!prices.length) { return null; }
    var lines = blockLines();
    missingPricesByModel(prices).forEach(function (entry) {
      lines.appendChild(missingPriceLine(entry.model, entry.prices));
    });
    return { label: 'No price', node: lines, cls: 'traffic-prices' };
  }

  function blockLines() {
    var lines = document.createElement('div');
    lines.className = 'traffic-lines';
    return lines;
  }

  function missingPricesByModel(prices) {
    var byModel = [];
    var at = Object.create(null);
    prices.forEach(function (p) {
      if (!(p.model in at)) {
        at[p.model] = byModel.length;
        byModel.push({ model: p.model, prices: [] });
      }
      byModel[at[p.model]].prices.push(p);
    });
    return byModel;
  }

  // A dimension no configuration key prices says so on its own row; the
  // unknown-lifetime write has no key by nature, so it says nothing more.
  function missingPriceLine(model, prices) {
    var ordered = prices.slice().sort(function (a, b) {
      return dimensionRank(a.dimension) - dimensionRank(b.dimension);
    });
    var line = document.createElement('div');
    line.className = 'traffic-line traffic-priceline';
    var name = document.createElement('span');
    name.className = 'traffic-stepname';
    name.textContent = model;
    line.appendChild(name);
    var tally = tallyList();
    ordered.forEach(function (p) {
      var isUnkeyed = p.config_key === null && p.dimension !== UNKNOWN_LIFETIME_DIMENSION;
      tally.appendChild(tallyRow(capitalized(p.dimension),
        isUnkeyed ? mutedCell('no configuration key') : null));
    });
    pricingTables(ordered).forEach(function (table) {
      var key = document.createElement('code');
      key.className = 'traffic-tally-value traffic-key';
      key.textContent = '[' + table + ']';
      tally.appendChild(tallyRow('Set in', key));
    });
    line.appendChild(tally);
    return line;
  }

  function mutedCell(text) {
    var cell = document.createElement('span');
    cell.className = 'traffic-tally-value traffic-tally-muted';
    cell.textContent = text;
    return cell;
  }

  // The order a price table lists its dimensions; any other sorts after
  // them, in the server's order.
  var PRICE_DIMENSION_ORDER = ['input', 'output', 'cache read'];

  function dimensionRank(dimension) {
    var at = PRICE_DIMENSION_ORDER.indexOf(dimension);
    return at < 0 ? PRICE_DIMENSION_ORDER.length : at;
  }

  // The distinct tables the server's keys sit in: each key is the table's
  // dotted path, then the field (a cache-write lifetime adds one more
  // segment). A model nickname in a key is a bare key, so it holds no dot.
  var PRICING_TABLE_SEGMENTS = 3;

  function pricingTables(prices) {
    var tables = [];
    prices.forEach(function (p) {
      if (p.config_key === null) { return; }
      var table = p.config_key.split('.').slice(0, PRICING_TABLE_SEGMENTS).join('.');
      if (tables.indexOf(table) < 0) { tables.push(table); }
    });
    return tables;
  }

  // An alias group's chain in order, one line per top-level step with its
  // share of the group's sent requests, then the ones served off the chain and
  // the ones with no provider recorded, each only when there were any: together
  // they are the sent requests, and endedEarlyBlock lists the others. A step
  // that names another alias reads as that alias.
  function aliasChainBlock(g) {
    if (!g.steps) { return null; }
    var total = num0(g.metrics.requests) - num0(g.metrics.not_sent_total);
    var block = blockLines();
    if (!g.steps.length) {
      block.appendChild(chainLine(null, 'this name resolves to no configured chain', null, total));
    }
    g.steps.forEach(function (s, i) {
      var line = chainLine('Step ' + (i + 1), s.step, s.requests, total);
      if (s.kind === ALIAS_STEP_KIND) {
        var via = line.querySelector('.traffic-stepname');
        via.insertBefore(attentionText('span', 'traffic-stepword', 'via alias '), via.firstChild);
      }
      var hint = globStepHint(s);
      if (hint) {
        var nameEl = line.querySelector('.traffic-stepname');
        nameEl.parentNode.insertBefore(hint, nameEl.nextSibling);
      }
      block.appendChild(line);
    });
    if (num0(g.off_chain) > 0) { block.appendChild(chainLine('off chain', null, g.off_chain, total)); }
    if (num0(g.not_dispatched) > 0) {
      block.appendChild(chainLine('no provider recorded', null, g.not_dispatched, total));
    }
    return { label: 'Alias chain', node: block, cls: 'traffic-chain' };
  }

  // An alias key ending in "*" is the router's one glob form, a prefix match
  // on the requested name; no other alias key may hold a "*".
  function globStepHint(s) {
    var isGlob = s.kind === ALIAS_STEP_KIND && s.step.length > 1 &&
      s.step.charAt(s.step.length - 1) === '*';
    if (!isGlob) { return null; }
    var hint = document.createElement('span');
    hint.className = 'traffic-stephint';
    hint.textContent = '(matches any model name starting with ' + s.step.slice(0, -1) + ')';
    return hint;
  }

  // A labelled line holds its label and, beside it, one value that wraps
  // within itself, as a label:value pair does.
  function chainLine(label, name, count, total) {
    var line = document.createElement('p');
    line.className = 'traffic-line traffic-step';
    if (label !== null) {
      var term = document.createElement('span');
      term.className = 'traffic-steplabel';
      term.textContent = label;
      line.appendChild(term);
    }
    var value = document.createElement('span');
    value.className = 'traffic-stepvalue';
    if (name !== null) {
      var nameEl = document.createElement('span');
      nameEl.className = 'traffic-stepname';
      nameEl.textContent = name;
      value.appendChild(nameEl);
    }
    if (count !== null) { value.appendChild(countShare(count, total)); }
    line.appendChild(value);
    return line;
  }

  // An exact count, so the step lines add up on screen, and its whole-percent
  // share of `total`; no share when that is zero.
  function countShare(n, total) {
    var span = document.createElement('span');
    span.className = 'traffic-count';
    var count = figure(String(num0(n)), ' req', null);
    count.classList.add('traffic-req');
    span.appendChild(count);
    if (total > 0) {
      span.appendChild(figure(shareText(n, total), '%', null));
    }
    return span;
  }

  // ---- traffic: the grouping picker ------------------------------------

  // Switch the grouping dimension. A view-state change: commitViewState
  // re-issues the query through the standard input-changed path (which aborts
  // the in-flight request and bumps the generation, so a late response for the
  // previous dimension cannot repaint this one) and records it in the address.
  function onGroupBy(dim) {
    if (terminal || dim === selectedGroupBy) { return; }
    commitViewState({ group: dim });
  }

  function groupByStrip() {
    var wrap = document.createElement('div');
    wrap.className = 'gbstrip';
    var label = document.createElement('span');
    label.className = 'gblabel';
    label.textContent = 'Group by';
    wrap.appendChild(label);
    var seg = document.createElement('div');
    seg.className = 'gbseg';
    GROUP_BYS.forEach(function (dim) { seg.appendChild(groupByButton(dim[0], dim[1])); });
    wrap.appendChild(seg);
    return wrap;
  }

  function groupByButton(dim, label) {
    var on = selectedGroupBy === dim;
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = 'usage-groupby-' + idKey(dim);
    btn.className = 'gbbtn' + (on ? ' gbbtn--on' : '');
    btn.setAttribute('aria-pressed', on ? 'true' : 'false');
    btn.textContent = label;
    btn.disabled = terminal;
    setAction(btn, 'group-by', dim);
    return btn;
  }
  // ---- end view:traffic ------------------------------------------------
