  // ---- DOM table helpers (textContent only, never innerHTML) -----------

  // The browser tests drive the tables, the refresh units and the value marks
  // (page_browser_sort_tests.rs, page_browser_locks_tests.rs,
  // page_browser_motion_tests.rs); the drawing is verified BY HAND -- see
  // dashboard-manual-checklist.md beside this source, and run it before
  // shipping a change here.

  // Column descriptors: C = text, I = text column of identifiers a reader
  // copies (monospace), N = numeric (right-aligned, sans, tabular),
  // R = row-header column (<th scope="row">) of words, K = row-header column
  // of identifiers, W = wrapping prose column.
  function C(label) { return { label: label }; }
  function I(label) { return { label: label, ident: true }; }
  function N(label) { return { label: label, num: true }; }
  function R(label) { return { label: label, row: true }; }
  function K(label) { return { label: label, row: true, ident: true }; }
  function W(label) { return { label: label, wrap: true }; }

  // ---- stable element ids and delegated actions ------------------------

  // Element ids are a contract, not decoration: a node that can hold focus,
  // be opened or be scrolled must come out of every rebuild with the same id,
  // so a later in-place update can match it. The scheme:
  //
  //   <view>-<name>                   a fixed control or table (`config-models`)
  //   <table>-<idKey(row key)>        a table row
  //   <row id>-toggle / -detail       that row's disclosure button / detail row
  //   <table>-wrap                    the table's scroll container
  //   <table>-sort-<idKey(column)>    a sortable column's header button
  //   <view>-<name>-<idKey(key)>      a control keyed by data (a provider card)
  //   <view>-<name>-<idKey(key)>...   a repeated list item (see uniqueItemId)
  //
  // Table ids are literal strings, unique across the script (page.rs checks
  // it). idKey encodes a data key into 'k' + [A-Za-z0-9_]* and is injective,
  // so two keys never share an id. An encoded key never contains '-', so the
  // last '-' of a row id splits it back into (table id, encoded key), and its
  // leading 'k' keeps it from ever equaling a fixed suffix such as `wrap`.
  // Nothing else (no counter, no render order) may enter an id.
  //
  // Some ids carry the builder file's prefix (`overview-`, `usage-`,
  // `health-`) rather than the id of the view that shows them (`now`,
  // `traffic`, `accounts`, `models`).
  function idKey(raw) {
    var s = String(raw);
    var out = 'k';
    for (var i = 0; i < s.length; i++) {
      var ch = s.charAt(i);
      out += /[A-Za-z0-9]/.test(ch) ? ch : '_' + s.charCodeAt(i).toString(16) + '_';
    }
    return out;
  }

  function rowDomId(tableId, rowKey) {
    return tableId + '-' + idKey(rowKey);
  }

  // The id of one item in a repeated list (a card, a check), whose `base` is
  // built from the item's own keys through idKey. A list whose items can be
  // identical (two byte-identical checks) tells the repeats apart by their
  // order among themselves; `seen` is one fresh object per list. The ordinal suffix adds a
  // segment no idKey-built base has, so it cannot equal another item's base.
  function uniqueItemId(base, seen) {
    var n = seen[base] || 0;
    seen[base] = n + 1;
    return n ? base + '-' + n : base;
  }

  // Mark `node` as the trigger of one ACTIONS entry (dash_90_chrome.js). No
  // builder attaches a listener: the delegated listener on the pane root or
  // the verdict strip dispatches by these attributes, so a rebuilt or reused
  // node always acts on what it currently says.
  function setAction(node, action, arg) {
    node.setAttribute('data-action', action);
    if (arg !== null && arg !== undefined) { node.setAttribute('data-arg', String(arg)); }
  }

  // A link to view `view`, labelled from the view's own label. The click is
  // dispatched through the `open-view` action; the href is the view's
  // address, so the link also works as a link (copied, opened in a new tab).
  // It carries the shared link look; a caller with its own placement swaps
  // the class.
  function viewLink(view) {
    var a = document.createElement('a');
    a.className = 'view-link';
    a.textContent = 'See ' + view.label;
    a.setAttribute('href', viewLinkHash(view.id));
    setAction(a, 'open-view', view.id);
    return a;
  }

  // A name the operator typed into the config (a provider entry, a seat, a
  // pool, a model nickname or upstream id). It is an identifier they copy,
  // so it is set in monospace on every view, at its context's size.
  function cfgName(name) {
    var span = document.createElement('span');
    span.className = 'cfg-name';
    span.textContent = String(name);
    return span;
  }

  // A `tag` of class `cls` holding config name `name` alone.
  function namedText(tag, cls, name) {
    var node = document.createElement(tag);
    node.className = cls;
    node.appendChild(cfgName(name));
    return node;
  }

  // `lead` in words, then config name `name`: "Pool seats".
  function wordsThenName(lead, name) {
    var frag = document.createDocumentFragment();
    frag.appendChild(document.createTextNode(lead));
    frag.appendChild(cfgName(name));
    return frag;
  }

  // Text a screen reader reads and the eye does not see.
  function srOnlyText(text) {
    var span = document.createElement('span');
    span.className = 'sr-only';
    span.textContent = text;
    return span;
  }

  // Give the focusable `node` a hint: its title, so a pointer and a screen
  // reader have it, which the page also draws beside the node while it holds
  // keyboard focus (syncHint in dash_90_chrome.js).
  function setHint(node, text) {
    node.title = text;
    node.classList.add('has-hint');
  }

  // A metric's name with its hint, a keyboard stop of its own for a place
  // that has no control to carry the hint. The hint is also visually hidden
  // text, for a reader moving through the page's text. On focus the node is
  // a group named by the label and described by the hint: with neither, its
  // title alone would be read as its name. `drawnOnly`, when given, is a
  // second line of the title that a screen reader is not handed here, because
  // the text beside the label already says it.
  function hintLabel(id, label, hint, drawnOnly) {
    var node = document.createElement('span');
    node.id = id;
    node.className = 'hint-label';
    node.tabIndex = 0;
    node.setAttribute('role', 'group');
    setHint(node, drawnOnly ? hint + '\n' + drawnOnly : hint);
    var name = document.createElement('span');
    name.id = id + '-name';
    name.textContent = label;
    node.appendChild(name);
    node.appendChild(srOnlyText(' - '));
    var said = srOnlyText(hint);
    said.id = id + '-hint';
    node.appendChild(said);
    node.setAttribute('aria-labelledby', name.id);
    node.setAttribute('aria-describedby', said.id);
    return node;
  }

  // A sortable column: `id` names it in the address
  // (`sort=<table>.<id>.<asc|desc>`) and `value(row)` is what it sorts by, a
  // number or a string of one type per column, or null when the row has none.
  function sortBy(col, id, value) {
    var out = {};
    Object.keys(col).forEach(function (k) { out[k] = col[k]; });
    out.sortId = id;
    out.sortValue = value;
    return out;
  }

  // Build a table with a visually-hidden caption, `scope="col"` headers,
  // and per-column alignment metadata. `id` is the table's stable id (see the
  // scheme above). `opts.expandable` prepends a leading control column whose
  // cells carry a disclosure button. `opts.sortable` turns each `sortBy`
  // column header into a button; it needs `opts.rowKey(row)`, and its rows
  // are added through fillRows.
  function mkTable(id, caption, cols, opts) {
    var expandable = !!(opts && opts.expandable);
    var sortable = !!(opts && opts.sortable);
    var rowKey = (opts && opts.rowKey) || null;
    if (sortable && typeof rowKey !== 'function') {
      throw new Error(id + ': a sortable table needs a rowKey');
    }
    var sort = sortable ? tableSort(id, cols) : null;
    var t = document.createElement('table');
    t.id = id;
    var cap = document.createElement('caption');
    cap.className = 'sr-only';
    cap.textContent = caption;
    t.appendChild(cap);
    var thead = document.createElement('thead');
    var hr = document.createElement('tr');
    if (expandable) {
      var eth = document.createElement('th');
      eth.scope = 'col';
      eth.appendChild(srOnlyText('Details'));
      hr.appendChild(eth);
    }
    cols.forEach(function (col) {
      hr.appendChild(headerCell(id, col, sortable && !!col.sortId, sort));
    });
    thead.appendChild(hr);
    t.appendChild(thead);
    var tb = document.createElement('tbody');
    t.appendChild(tb);
    return { t: t, tb: tb, cols: cols, id: id, caption: caption, expandable: expandable,
      rowKey: rowKey, sort: sort };
  }

  // One column header. A sortable one holds a button carrying the
  // `sort-column` action, and the header of the sorted column says which way
  // through `aria-sort`. The column's title is the button's hint as well as
  // the cell's hover, and stays out of the cell's text, which a screen reader
  // repeats for every figure under it.
  function headerCell(tableId, col, sortable, sort) {
    var th = document.createElement('th');
    th.scope = 'col';
    if (col.title) { th.title = col.title; }
    if (col.num) { th.className = 'num'; }
    if (!sortable) {
      th.textContent = col.label;
      return th;
    }
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = tableId + '-sort-' + idKey(col.sortId);
    btn.className = 'sort-btn';
    btn.textContent = col.label;
    if (col.title) { setHint(btn, col.title); }
    setAction(btn, 'sort-column', tableId + '.' + col.sortId);
    if (sort && sort.col === col) {
      th.setAttribute('aria-sort', sort.dir === 'desc' ? 'descending' : 'ascending');
    }
    th.appendChild(btn);
    return th;
  }

  // The page's sort selection (`selectedSort`, `<table>.<column>.<dir>`) as it
  // applies to table `tableId`: the sorted column and direction, or null.
  function tableSort(tableId, cols) {
    if (!selectedSort) { return null; }
    var parts = selectedSort.split('.');
    if (parts[0] !== tableId) { return null; }
    for (var i = 0; i < cols.length; i++) {
      if (cols[i].sortId === parts[1]) { return { col: cols[i], dir: parts[2] }; }
    }
    return null;
  }

  // Add `rows` to a keyed table through `emit(row, key)`: in builder order
  // when the table is unsorted, else sorted on a copy by the sorted column,
  // absent values last in both directions and ties by row key ascending. A
  // row without a non-empty string key, or with another row's key, throws:
  // two rows sharing an id cannot both keep their nodes, so the section's
  // boundary draws its error card instead.
  function fillRows(tbl, rows, emit) {
    var keyed = rows.map(function (row) { return { row: row, key: tbl.rowKey(row) }; });
    checkRowKeys(tbl.id, keyed);
    if (tbl.sort) {
      var value = tbl.sort.col.sortValue;
      keyed.forEach(function (k) { k.value = value(k.row); });
      keyed.sort(rowComparator(tbl.sort.dir === 'desc' ? -1 : 1));
    }
    keyed.forEach(function (k) { emit(k.row, k.key); });
  }

  function checkRowKeys(tableId, keyed) {
    var seen = Object.create(null);
    keyed.forEach(function (k) {
      if (typeof k.key !== 'string' || k.key === '') {
        throw new Error(tableId + ': a row has no key');
      }
      if (seen[k.key]) { throw new Error(tableId + ': two rows share a key'); }
      seen[k.key] = true;
    });
  }

  function isAbsentSortValue(v) {
    return v === null || v === undefined || (typeof v === 'number' && isNaN(v));
  }

  function rowComparator(sign) {
    return function (a, b) {
      var aAbsent = isAbsentSortValue(a.value);
      var bAbsent = isAbsentSortValue(b.value);
      if (aAbsent !== bAbsent) { return aAbsent ? 1 : -1; }
      if (!aAbsent) {
        var byValue = a.value < b.value ? -1 : (a.value > b.value ? 1 : 0);
        if (byValue) { return byValue * sign; }
      }
      return a.key < b.key ? -1 : (a.key > b.key ? 1 : 0);
    };
  }

  // A table wrapped so it scrolls INSIDE its card: the page itself never
  // scrolls sideways, down to 720 px. A table whose cells hold no control
  // would leave its hidden columns out of keyboard reach, so the scroller
  // itself takes focus, as a region named after its table.
  function tableScroll(tbl) {
    var wrap = document.createElement('div');
    wrap.className = 'tablewrap';
    wrap.id = tbl.id + '-wrap';
    wrap.tabIndex = 0;
    wrap.setAttribute('role', 'region');
    wrap.setAttribute('aria-label', tbl.caption);
    wrap.appendChild(tbl.t);
    return wrap;
  }

  function cellNode(col, cell) {
    var node = document.createElement(col.row ? 'th' : 'td');
    if (col.row) { node.scope = 'row'; }
    if (col.ident) { node.className = 'row-ident'; }
    if (col.num) { node.className = 'num'; }
    if (col.wrap) { node.className = 'wrap'; }
    if (cell instanceof Node) {
      node.appendChild(cell);
    } else {
      node.textContent = (cell === null || cell === undefined) ? '-' : String(cell);
      if (col.num) { markValue(node, node.textContent); }
    }
    return node;
  }

  // Append one plain row. Cells are parallel to the table's columns; a cell
  // may be a raw value (rendered via textContent) or a Node (a pill).
  function trow(tbl, cells) {
    var tr = document.createElement('tr');
    tbl.cols.forEach(function (col, i) { tr.appendChild(cellNode(col, cells[i])); });
    tbl.tb.appendChild(tr);
  }

  // Append an expandable row: the primary cells plus a hidden detail row
  // holding the row's detail panel (`detail`, see detailPanel) toggled by a
  // keyboard-accessible disclosure button. The WHOLE primary row is
  // clickable (the button stays the visible affordance): both carry the
  // `row-toggle` action, and the delegated dispatch acts on the NEAREST
  // marked ancestor of a click, so a button click toggles once, never twice.
  // Expansion persists across poll rebuilds via the `expanded` map keyed by
  // (table id, encoded row key). An optional `rowClass` de-emphasizes the
  // primary row (zero-traffic). An optional `rowName` names the row in its
  // toggle's label when the key is not what the row shows; the ids always
  // come from the key.
  function xrow(tbl, rowKey, cells, detail, rowClass, rowName) {
    var rid = rowDomId(tbl.id, rowKey);
    var open = getExpanded(tbl.id, idKey(rowKey));
    var tr = document.createElement('tr');
    tr.id = rid;
    tr.className = 'exp-row' + (rowClass ? ' ' + rowClass : '');
    setAction(tr, 'row-toggle', rid);

    var detailRow = document.createElement('tr');
    detailRow.className = 'detail-row';
    detailRow.id = rid + '-detail';
    var dcell = document.createElement('td');
    dcell.colSpan = tbl.cols.length + 1;
    dcell.appendChild(detailPanel(detail));
    detailRow.appendChild(dcell);
    detailRow.hidden = !open;

    var extd = document.createElement('td');
    extd.className = 'exp-cell';
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = rid + '-toggle';
    btn.className = 'exp-btn';
    btn.setAttribute('aria-controls', detailRow.id);
    btn.setAttribute('aria-label', 'Details for ' + (rowName || rowKey));
    setAction(btn, 'row-toggle', rid);
    paintRowToggle(btn, open);
    extd.appendChild(btn);
    tr.appendChild(extd);

    tbl.cols.forEach(function (col, i) { tr.appendChild(cellNode(col, cells[i])); });
    tbl.tb.appendChild(tr);
    tbl.tb.appendChild(detailRow);
  }

  function paintRowToggle(btn, open) {
    btn.setAttribute('aria-expanded', open ? 'true' : 'false');
    btn.textContent = open ? 'v' : '>';
  }

  // The `row-toggle` action. `rid` is the row id; its last '-' separates the
  // table id from the encoded row key (see idKey). The open state is read
  // from `expanded` now, at click time, and the row's current nodes are
  // looked up by id, so the toggle never acts on a node a rebuild replaced.
  function onRowToggle(rid) {
    var cut = rid.lastIndexOf('-');
    if (cut <= 0) { return; }
    var tableId = rid.slice(0, cut);
    var key = rid.slice(cut + 1);
    var nowOpen = !getExpanded(tableId, key);
    setExpanded(tableId, key, nowOpen);
    var btn = el(rid + '-toggle');
    var detailRow = el(rid + '-detail');
    if (btn) { paintRowToggle(btn, nowOpen); }
    if (detailRow) { detailRow.hidden = !nowOpen; }
  }

  // ---- the detail panel ------------------------------------------------
  //
  // The one layout of every opened row: key and value pairs, one per line,
  // the key in a column of one fixed width (--col-detail-key) on every panel
  // of the page, then the panel's blocks (a list, a nested panel or
  // table), each on its own line under the pairs in the order
  // given, its label in the key column and its content in the value column.
  // Every value of every panel starts at one left edge. A caller leaves out
  // a pair or block that has no value for its row; as the key column never
  // sizes to its keys, nothing else moves sideways.
  //
  //   detail.pairs   [key, value] or [key, value, keyHint]. A value is text
  //                  or a Node; a keyHint is the key's tooltip, also read
  //                  by a screen reader.
  //   detail.blocks  { label, node, cls } in display order; a null entry is
  //                  skipped and a null label leaves the key cell empty.
  //                  `cls` is added to the block's own element.
  //
  // A panel with nothing at all says so rather than opening onto an empty
  // box, which reads as a click that did not work.
  function detailPanel(detail) {
    var pairs = detail.pairs || [];
    var blocks = (detail.blocks || []).filter(function (b) { return !!b; });
    if (!pairs.length && !blocks.length) { return noDetailLine(); }
    var panel = document.createElement('div');
    panel.className = 'dpanel';
    if (pairs.length) { panel.appendChild(buildDefList(pairs)); }
    blocks.forEach(function (b) { panel.appendChild(panelBlock(b)); });
    return panel;
  }

  // The panel's key and value lines, also a card's facts (an Accounts seat
  // driver). textContent only.
  function buildDefList(pairs) {
    if (!pairs.length) { return noDetailLine(); }
    var dl = document.createElement('dl');
    dl.className = 'deflist';
    pairs.forEach(function (p) {
      var wrap = document.createElement('div');
      wrap.className = 'def';
      wrap.appendChild(defKey(p[0], p[2]));
      wrap.appendChild(defValue(p[1]));
      dl.appendChild(wrap);
    });
    return dl;
  }

  function defKey(text, hint) {
    var dt = document.createElement('dt');
    dt.textContent = text;
    if (hint) {
      dt.title = hint;
      dt.appendChild(srOnlyText(' (' + hint + ')'));
    }
    return dt;
  }

  function defValue(value) {
    var dd = document.createElement('dd');
    if (value instanceof Node) {
      dd.appendChild(value);
    } else {
      dd.textContent = (value === null || value === undefined) ? '-' : String(value);
    }
    return dd;
  }

  function panelBlock(block) {
    var wrap = document.createElement('div');
    wrap.className = 'dpanel-block' + (block.cls ? ' ' + block.cls : '');
    if (block.label !== null && block.label !== undefined) {
      var head = document.createElement('h3');
      head.className = 'dpanel-label';
      head.textContent = block.label;
      wrap.appendChild(head);
    }
    var body = document.createElement('div');
    body.className = 'dpanel-body';
    body.appendChild(block.node);
    wrap.appendChild(body);
    return wrap;
  }

  function noDetailLine() {
    var p = document.createElement('p');
    p.className = 'nodetail';
    p.textContent = 'No additional detail for this row.';
    return p;
  }

  // Value-domain token cell: raw wire string as textContent, styled by a
  // class keyed on the exact string. `prefix + '-' + raw` plus the `.tok`
  // fallback, so an unknown token stays readable and unstyled. Families that
  // carry a colorblind-safe leading dot get an explicit `.tok-dot` marker so
  // the dot is keyed on the family, never on a substring of the raw token.
  var DOT_FAMILIES = { circuit: 1, elig: 1, reach: 1, status: 1, qstatus: 1, actstatus: 1 };
  function tok(prefix, raw) {
    var span = document.createElement('span');
    span.className = 'tok ' + prefix + '-' + raw + (DOT_FAMILIES[prefix] ? ' tok-dot' : '');
    span.textContent = (raw === null || raw === undefined) ? '-' : String(raw);
    return span;
  }

  // A `.tok` pill whose COLOR class stays keyed on the raw wire token (so
  // styling is unaffected) but whose VISIBLE text is the humanized label
  // and whose title preserves the raw token / meaning. Unknown token ->
  // raw passthrough with no tooltip, exactly like `tok`.
  function tokLabeled(prefix, family, raw) {
    var span = tok(prefix, raw);
    var lab = labelFor(family, raw);
    span.textContent = lab.label;
    if (lab.title) { span.title = lab.title; }
    return span;
  }

  // A native default-collapsed disclosure: a summary line plus arbitrary
  // content. No JS state and no mutation affordance -- used for list-shaped
  // detail that must stay reachable (data floor) without dominating a tab.
  function buildExpander(id, summaryText, contentNode) {
    var det = document.createElement('details');
    det.id = id;
    var sum = document.createElement('summary');
    sum.textContent = summaryText;
    det.appendChild(sum);
    det.appendChild(contentNode);
    return det;
  }

  // Relative age from the SERVER clock: max(0, nowMs - ms). Serves a circuit's
  // "open for" duration (from open_since_ms) and a learned negative's
  // last-observation age (from last_seen_ms). `nowMs` is the as_of of the
  // record the input came from -- passed in per section rather than read off a
  // shared render clock, because a page-global clock would age one panel's
  // figures against another panel's as_of. A null / absent input (closed /
  // post-restart, or no last_seen) or an unusable clock renders "-" -- never a
  // negative age, never invented pre-restart history.
  function ageSince(ms, nowMs) {
    if (ms === null || ms === undefined || !isFinite(nowMs)) {
      return '-';
    }
    return humanDuration(Math.max(0, nowMs - Number(ms)));
  }

  // The instant a record's figures are read against: the record's OWN as_of.
  // Never Date.now(), so client skew can neither invent an age nor un-elapse a
  // reset; never a sibling source's as_of, so one panel's clock cannot age
  // another's data.
  function panelNowMs(rec) {
    var parsed = Date.parse(rec.asOf);
    return isFinite(parsed) ? parsed : NaN;
  }

  // A humanized numeric cell that carries the error color only when the
  // value is positive (errors / negative signals), else a plain figure.
  // Renders through magSpan so its K/M/B suffix stays muted like the rest.
  function negCell(n) {
    var span = magSpan(n);
    if (num0(n) > 0) { span.classList.add('neg'); }
    return span;
  }

  // A welcoming empty / not-yet-populated state. Never a grid of zeros. A
  // title that says it all takes no body.
  function emptyCard(title, bodyText, facts) {
    var card = document.createElement('div');
    card.className = 'card empty';
    var inner = document.createElement('div');
    inner.className = 'empty-inner';
    var h = document.createElement('div');
    h.className = 'empty-title';
    h.textContent = title;
    inner.appendChild(h);
    if (bodyText) {
      var p = document.createElement('div');
      p.className = 'empty-body';
      p.textContent = bodyText;
      inner.appendChild(p);
    }
    if (facts && facts.length) {
      var row = document.createElement('div');
      row.className = 'empty-facts';
      facts.forEach(function (f) {
        var s = document.createElement('span');
        s.textContent = f;
        row.appendChild(s);
      });
      inner.appendChild(row);
    }
    card.appendChild(inner);
    return card;
  }

  // ---- quantitative render helpers -------------------------------------

  // Magnitude number with a smaller, muted K/M/B suffix in its own span.
  // Number formatting is IDENTICAL to humanCount (humanCount stays untouched
  // for deflists / footnotes); this only splits the suffix for typography and
  // de-emphasizes a zero / absent value.
  function magSpan(n) {
    var span = document.createElement('span');
    if (n === null || n === undefined || !isFinite(Number(n))) {
      markValue(span, '-');
      span.className = 'mag-zero';
      span.textContent = '-';
      return span;
    }
    var x = Number(n), neg = x < 0, a = Math.abs(x);
    markValue(span, x);
    if (x === 0) { span.className = 'mag-zero'; }
    if (a < 10000) {
      span.appendChild(document.createTextNode((neg ? '-' : '') + String(Math.trunc(a))));
      return span;
    }
    var v, s;
    if (a >= 1e9) { v = a / 1e9; s = 'B'; }
    else if (a >= 1e6) { v = a / 1e6; s = 'M'; }
    else { v = a / 1e3; s = 'K'; }
    var body = v.toFixed(1);
    if (body.slice(-2) === '.0') { body = body.slice(0, -2); }
    span.appendChild(document.createTextNode((neg ? '-' : '') + body));
    var unit = document.createElement('span');
    unit.className = 'unit';
    unit.textContent = s;
    span.appendChild(unit);
    return span;
  }

  // SVG namespace for the sparklines. All sparkline SVG is built with
  // createElementNS + setAttribute ONLY -- every attribute value is numeric-
  // by-construction (viewBox, polyline points) or a static literal, so no
  // wire / user string is ever written into the DOM as markup. This keeps the
  // page's textContent-only posture (innerHTML is never used) and the
  // page.rs mutation-channel scan intact (this namespace literal opens with a
  // quote-then-letter, not a quote-then-slash, so it is not a path literal).
  var SVG_NS = 'http://www.w3.org/2000/svg';

  // Hand-rolled trend sparkline over `{t, v}` samples (a query series'
  // buckets, keyed by bucket start). The polyline splits into independent
  // segments wherever the inter-sample gap exceeds `gapMs`, so a hole in the
  // grid renders as a break, never a line drawn across it. A sample whose `v`
  // is null or not a finite number is absent: it breaks the run the same way
  // and is left out of the vertical scale, while a measured 0 is plotted.
  function sparkline(samples, gapMs) {
    return sparkSvg([{ samples: samples, b: false, fill: false }], gapMs);
  }

  // A single-series sparkline whose area under the curve is filled. The fill
  // belongs to a series that stands alone: two series sharing one scale would
  // occlude each other, so a pair stays lines.
  function sparkArea(samples, gapMs) {
    return sparkSvg([{ samples: samples, b: false, fill: true }], gapMs);
  }

  // Two series on ONE shared vertical scale so the pair is comparable at a
  // glance (per-series scaling would make a small series look like a large
  // one). The second rides the second data hue.
  function sparklinePair(a, b, gapMs) {
    return sparkSvg([{ samples: a, b: false, fill: false }, { samples: b, b: true, fill: false }], gapMs);
  }

  // The shared sparkline geometry. The vertical scale fits the min/max of
  // EVERY series' present samples with a div-by-zero guard (a flat series
  // draws a centered line, or the baseline with no fill when every sample is
  // zero); the horizontal one spans every sample's own
  // timestamp, absent ones included, so a point sits where its bucket starts
  // rather than on an assumed stride.
  function sparkSvg(series, gapMs) {
    var W = 120, H = 24;
    var svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', 'spark');
    svg.setAttribute('viewBox', '0 0 ' + W + ' ' + H);
    svg.setAttribute('preserveAspectRatio', 'none');
    svg.setAttribute('aria-hidden', 'true');
    var all = [];
    series.forEach(function (s) { if (s.samples) { all = all.concat(s.samples); } });
    var present = all.filter(isPresentSample);
    if (present.length < 2) { return svg; }
    var min = present[0].v, max = present[0].v, t0 = all[0].t, t1 = all[0].t;
    present.forEach(function (s) {
      if (s.v < min) { min = s.v; }
      if (s.v > max) { max = s.v; }
    });
    all.forEach(function (s) {
      if (s.t < t0) { t0 = s.t; }
      if (s.t > t1) { t1 = s.t; }
    });
    var vspan = max - min, tspan = t1 - t0;
    var isAllZero = min === 0 && max === 0;
    var flatY = isAllZero ? H - 2 : H / 2;
    function px(s) {
      var x = tspan > 0 ? (s.t - t0) / tspan * W : W;
      var y = vspan > 0 ? (H - 2) - ((s.v - min) / vspan) * (H - 4) : flatY;
      return x.toFixed(1) + ',' + y.toFixed(1);
    }
    series.forEach(function (s) {
      if (s.samples && s.samples.length >= 2) { drawSegments(svg, s, s.fill && !isAllZero, gapMs, px, H); }
    });
    return svg;
  }

  // Append one series as one polyline per gap-free run of present samples,
  // each run optionally backed by the area under it. The area is a polygon
  // closed on the baseline rather than a filled polyline, so a run with a hole
  // beside it fills only its own span.
  function drawSegments(svg, series, isFilled, gapMs, px, H) {
    var samples = series.samples;
    var seg = [];
    function flush() {
      if (seg.length >= 2) {
        if (isFilled) { svg.appendChild(areaPolygon(seg, H)); }
        var pl = document.createElementNS(SVG_NS, 'polyline');
        pl.setAttribute('points', seg.join(' '));
        if (series.b) { pl.setAttribute('class', 'series-b'); }
        svg.appendChild(pl);
      }
      seg = [];
    }
    for (var i = 0; i < samples.length; i++) {
      if (!isPresentSample(samples[i])) { flush(); continue; }
      if (i > 0 && gapMs > 0 && (samples[i].t - samples[i - 1].t) > gapMs) { flush(); }
      seg.push(px(samples[i]));
    }
    flush();
  }

  function isPresentSample(s) {
    return typeof s.v === 'number' && isFinite(s.v);
  }

  // The run's own points plus the two baseline corners under its first and last
  // sample. Every coordinate is numeric-by-construction, exactly as the
  // polyline points are.
  function areaPolygon(seg, H) {
    var firstX = seg[0].split(',')[0];
    var lastX = seg[seg.length - 1].split(',')[0];
    var poly = document.createElementNS(SVG_NS, 'polygon');
    poly.setAttribute('points',
      firstX + ',' + H + ' ' + seg.join(' ') + ' ' + lastX + ',' + H);
    return poly;
  }

  // A title + optional hint header row. Shared by `card` and by sections that
  // are deliberately NOT cards (a set of separate objects rather than one
  // reading), so both carry identical header typography.
  // `title` is text, or a node when part of it is a config name.
  function sectionHead(title, hint) {
    var head = document.createElement('div');
    head.className = 'card-head';
    var h = document.createElement('h2');
    h.className = 'card-title';
    if (title instanceof Node) { h.appendChild(title); } else { h.textContent = title; }
    head.appendChild(h);
    if (hint) {
      var hp = document.createElement('span');
      hp.className = 'card-hint';
      hp.textContent = hint;
      head.appendChild(hp);
    }
    return head;
  }

  // A login's word, one list for every view that names one; null for a state
  // this build does not know, which each view words for itself.
  var LOGIN_WORDS = {
    usable: 'usable',
    unusable: 'unusable',
    parked: 'parked',
    not_built: 'failed to load'
  };
  var LOGGED_IN = 'logged in';

  function loginWord(state, isSubscription) {
    if (state === 'usable' && isSubscription) { return LOGGED_IN; }
    return Object.prototype.hasOwnProperty.call(LOGIN_WORDS, state) ? LOGIN_WORDS[state] : null;
  }

  // A login the meter holds no reading for. The meter starts empty with the
  // daemon, so a reading from before the restart can exist in the ledger.
  var NO_READING = 'no reading since restart';

  // A login's color, one rule for every view that draws one: `usable`;
  // `blocked` (amber) for a known state that is not usable while its pool
  // still has a usable login, or when it is in no pool; `broken` (red) when
  // no login in its pool is usable; `other` (neutral) for a state this build
  // does not know. `poolHasUsable` is null for an account in no pool.
  function loginKind(state, poolHasUsable) {
    if (state === 'usable') { return 'usable'; }
    if (loginWord(state, false) === null) { return 'other'; }
    return poolHasUsable === false ? 'broken' : 'blocked';
  }

  // The pools, among every account row of the accounts panel, with at least
  // one usable login: name -> true.
  function poolsWithUsableLogin(rows) {
    var out = Object.create(null);
    rows.forEach(function (row) {
      if (!isPlainObject(row) || !Array.isArray(row.pools) || !isPlainObject(row.credential)) { return; }
      if (row.credential.state !== 'usable') { return; }
      row.pools.forEach(function (pool) { out[String(pool)] = true; });
    });
    return out;
  }

  // A command or token the operator copies: focusable, so Tab reaches it,
  // and marked with COPY_ATTR, so Ctrl+A / Cmd+A while it has focus selects
  // its text alone (the delegated keydown in dash_90_chrome.js) rather than
  // the whole page.
  var COPY_ATTR = 'data-copy';

  function copyableCode(cls, value) {
    var code = document.createElement('code');
    code.className = cls;
    code.tabIndex = 0;
    code.setAttribute(COPY_ATTR, '');
    code.textContent = String(value);
    return code;
  }

  // A refresh unit is a section the in-place update holds back, whole, while
  // the operator has text selected inside it (morphPanel), so a selection is
  // never cut by a refresh, except in an attention item that recovers
  // (isRecovery). Card and section wrappers mark themselves with a key naming
  // the section, unique within its view: a unit is held only against its own
  // rebuild, never against another section the morph happens to pair it with.
  var REFRESH_UNIT_ATTR = 'data-unit';

  function markRefreshUnit(node, key) {
    node.setAttribute(REFRESH_UNIT_ATTR, key);
    return node;
  }

  // A figure, a numeric cell or a meter carries its raw value in VALUE_ATTR,
  // so a refresh can tell a reading that moved from one that was only drawn
  // again. A value that differs on a node the morph keeps is marked with
  // CHANGED_CLASS (morphGate), whose fade (dash_base.css) clears the mark when
  // it ends; reduced motion turns the fade off, and the mark then stays,
  // invisible, until the value moves again.
  var VALUE_ATTR = 'data-v';
  var CHANGED_CLASS = 'changed';
  var CHANGE_ANIMATION = 'changefade';

  function markValue(node, raw) {
    node.setAttribute(VALUE_ATTR, String(raw));
    return node;
  }

  // The morph copies the fresh node's classes onto the kept one, so the mark
  // is set on `freshNode`, and carried there while an unchanged value is
  // still fading. A kept node still fading from an earlier change loses its
  // mark and has its style flushed first: re-adding a class already present
  // would not restart the fade.
  function markChangedValue(oldNode, freshNode) {
    if (oldNode.nodeType !== 1 || freshNode.nodeType !== 1) { return; }
    var was = oldNode.getAttribute(VALUE_ATTR);
    var now = freshNode.getAttribute(VALUE_ATTR);
    if (was === null || now === null) { return; }
    var fading = oldNode.classList.contains(CHANGED_CLASS);
    if (was !== now && fading) {
      oldNode.classList.remove(CHANGED_CLASS);
      void oldNode.offsetWidth;
    }
    if (was !== now || fading) { freshNode.classList.add(CHANGED_CLASS); }
  }

  function clearChangedValue(e) {
    if (e.animationName === CHANGE_ANIMATION && e.target.classList) {
      e.target.classList.remove(CHANGED_CLASS);
    }
  }

  // A card shell with a title, an optional hint, and a body. The single
  // container every tab section builds into, so card chrome lives in one
  // place rather than once per tab.
  function card(title, hint, bodyNode) {
    var c = markRefreshUnit(document.createElement('div'), title);
    c.className = 'card';
    c.appendChild(sectionHead(title, hint));
    if (bodyNode) { c.appendChild(bodyNode); }
    return c;
  }

  // A vertical stack of sections, the shape a tab body returns so its sections
  // sit on the 8px rhythm.
  function tabStack() {
    var stack = document.createElement('div');
    stack.className = 'tabstack';
    return stack;
  }

  // A big figure: the numeral plus an optional faint unit slot on either side
  // (a leading one for a currency mark, a trailing one for a magnitude). A zero
  // or absent value de-emphasizes whole -- a zero is faint, never an error.
  function figure(text, unit, pre) {
    var span = markValue(document.createElement('span'), (pre || '') + text + (unit || ''));
    if (text === '-' || text === '0' || text === '0.00') { span.classList.add('mag-zero'); }
    if (pre) { span.appendChild(unitSlot(pre)); }
    span.appendChild(document.createTextNode(text));
    if (unit) { span.appendChild(unitSlot(unit)); }
    return span;
  }

  function unitSlot(text) {
    var u = document.createElement('span');
    u.className = 'unit';
    u.textContent = text;
    return u;
  }

  // A figure that carries no measurement at all (an unpriced cost, a metric
  // the window never observed): the word itself, de-emphasized.
  function faintFigure(text) {
    var span = figure(text, null, null);
    span.classList.add('mag-zero');
    return span;
  }

  // A millisecond span split into numeral + unit, promoted to seconds past a
  // full second so a tile never shows five digits of milliseconds. A
  // null or non-positive input means the metric was never observed (the
  // server sends null for it, and no real latency is 0ms), so it reads as
  // absent rather than as an instant response.
  function msParts(ms) {
    var v = num0(ms);
    if (v <= 0) { return { v: '-', u: '' }; }
    if (v < 1000) { return { v: String(Math.round(v)), u: ' ms' }; }
    return { v: (v / 1000).toFixed(1), u: ' s' };
  }

  function msText(ms) {
    var p = msParts(ms);
    return p.v + p.u;
  }

  // A dollar amount at a precision that never rounds a small one away: cents at a
  // dollar and above, tenths of a cent below it. An amount that is not a
  // number is unknown, and reads as absent, never as a zero.
  function money(v) {
    if (!isFiniteNumber(v)) { return '-'; }
    if (v === 0) { return '0.00'; }
    return Math.abs(v) >= 1 ? v.toFixed(2) : v.toFixed(3);
  }

  // A faint one-line note under a tile's figure, carrying the error color only
  // when it reports a negative signal.
  function subNote(text, neg) {
    var span = document.createElement('span');
    if (neg) { span.className = 'neg'; }
    span.textContent = text;
    return span;
  }

  // An entrance is a class a node is built carrying, whose animation plays
  // once when the node first appears: a bar fill grows to its value
  // (BAR_GROW_CLASS), a needs-attention item slides in (ATTN_ENTER_CLASS).
  // The class comes off each node once it has been on the page as long as
  // its duration token, by the page's own clock rather than animationend:
  // after every morph (settleEntrances), in the same task as the morph that
  // copied it back onto the kept node, so a refresh never plays an entrance
  // again and only a node the morph did not match (a new id) plays one, and
  // by a timer at its end when no morph comes. A node a later morph keeps
  // inside its entrance keeps the class, so a second source answering right
  // after the first paint does not cut it short. A pane being hidden ends
  // every entrance in it for good (stopEntrances), so the morph that redraws
  // it when it is shown again cannot carry the class back: showing a pane
  // after `hidden` restarts any animation still set in it.
  var BAR_GROW_CLASS = 'bar-grow';
  var ATTN_ENTER_CLASS = 'attn-enter';
  var ENTRANCES = [
    { nodes: '.meter-fill, .sharebar-fill', cls: BAR_GROW_CLASS, token: '--dur-enter' },
    { nodes: '.attn-item', cls: ATTN_ENTER_CLASS, token: '--dur-enter-item' }
  ];
  var entranceDrawnAt = new WeakMap();
  var entranceTimers = new WeakMap();
  var entranceMs = null;

  function settleEntrances(parent) {
    var now = performance.now();
    if (entranceMs === null) {
      entranceMs = ENTRANCES.map(function (kind) { return tokenMs(kind.token); });
    }
    var nextMs = null;
    ENTRANCES.forEach(function (kind, i) {
      Array.prototype.forEach.call(parent.querySelectorAll(kind.nodes), function (node) {
        if (!entranceDrawnAt.has(node)) { entranceDrawnAt.set(node, now); }
        var left = entranceMs[i] - (now - entranceDrawnAt.get(node));
        if (left <= 0) {
          node.classList.remove(kind.cls);
        } else if (node.classList.contains(kind.cls)) {
          nextMs = nextMs === null ? left : Math.min(nextMs, left);
        }
      });
    });
    clearTimeout(entranceTimers.get(parent));
    if (nextMs !== null) {
      entranceTimers.set(parent, setTimeout(function () { settleEntrances(parent); }, nextMs));
    }
  }

  function stopEntrances(root) {
    ENTRANCES.forEach(function (kind) {
      Array.prototype.forEach.call(root.querySelectorAll(kind.nodes), function (node) {
        entranceDrawnAt.set(node, -Infinity);
        node.classList.remove(kind.cls);
      });
    });
  }

  // A duration token's value in milliseconds; one that does not read as a
  // duration is 0, so a bar is never held growing.
  function tokenMs(name) {
    var raw = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    var n = parseFloat(raw);
    if (!isFinite(n)) { return 0; }
    return /ms$/.test(raw) ? n : n * 1000;
  }

  // A thin proportion bar: a hairline track with a fill sized by --pct. Used
  // where the proportion rides UNDER a reading rather than behind a numeric
  // cell (which is barCell's job).
  function shareBar(pct) {
    var track = document.createElement('span');
    track.className = 'sharebar';
    var fill = document.createElement('span');
    fill.className = 'sharebar-fill ' + BAR_GROW_CLASS;
    var clamped = Math.max(0, Math.min(100, isFinite(pct) ? pct : 0));
    fill.style.setProperty('--pct', clamped);
    markValue(fill, clamped);
    track.appendChild(fill);
    return track;
  }

  // A usage window this full reads amber, and red once at or over its
  // limit. The same line the needs-attention list draws for a nearly used
  // window.
  var USAGE_NEAR_LIMIT = 0.9;
  var USAGE_LEVEL_WORDS = { near: 'nearly used', full: 'at limit' };

  function usageLevel(used) {
    if (!isFinite(used)) { return 'calm'; }
    if (used >= 1) { return 'full'; }
    return used > USAGE_NEAR_LIMIT ? 'near' : 'calm';
  }

  // The list one seat's usage meters share: every meter in it takes the
  // list's columns, so their labels, bars and figures line up.
  function usageMeterList(extraClass) {
    var list = document.createElement('div');
    list.className = extraClass ? 'meters ' + extraClass : 'meters';
    return list;
  }

  // One usage window, the one meter Now and Accounts both draw: its label,
  // its bar and its used figure on one line, then the reset on a line of
  // its own under the bar (the level word under the label), then any notes
  // the view adds. `spec`:
  //   id      the row's element id, or absent
  //   label   the window's name
  //   labelHidden  whether the label is spoken only, for a meter whose
  //           column head already names the window
  //   used    the used fraction; NaN when unread, which draws no bar and a
  //           faint "-" rather than a measured-looking 0%
  //   reset   the reset text, or null for none
  //   stale   whether the reading is stale (dims the fill, mutes the figure)
  //   reading the reading's age and source for the tooltip and spoken name,
  //           or null when a note already shows it
  //   notes   nodes for the line under the reset, or absent
  function usageMeter(spec) {
    var used = isFinite(spec.used) ? Math.max(0, spec.used) : NaN;
    var level = usageLevel(used);
    var row = document.createElement('div');
    if (spec.id) { row.id = spec.id; }
    row.className = 'meter meter--' + level + (spec.stale ? ' meter--stale' : '');
    row.appendChild(meterText(spec.labelHidden ? 'meter-label sr-only' : 'meter-label', spec.label));
    if (isFinite(used)) { row.appendChild(meterBar(used)); }
    row.appendChild(meterFigure(used));
    if (USAGE_LEVEL_WORDS[level]) { row.appendChild(meterText('meter-word', USAGE_LEVEL_WORDS[level])); }
    if (spec.reset !== null && spec.reset !== undefined) {
      row.appendChild(meterText('meter-reset', spec.reset));
    }
    var notes = spec.notes || [];
    if (notes.length) {
      var line = document.createElement('div');
      line.className = 'meter-notes';
      notes.forEach(function (n) { line.appendChild(n); });
      row.appendChild(line);
    }
    if (spec.reading) {
      row.title = spec.reading;
      row.appendChild(srOnlyText(' - ' + spec.reading));
    }
    return row;
  }

  function meterBar(used) {
    var track = document.createElement('span');
    track.className = 'meter-bar';
    var fill = document.createElement('span');
    fill.className = 'meter-fill ' + BAR_GROW_CLASS;
    var pct = Math.min(100, used * 100);
    fill.style.setProperty('--pct', pct);
    markValue(fill, pct);
    track.appendChild(fill);
    return track;
  }

  function meterFigure(used) {
    var cell = document.createElement('span');
    cell.className = 'meter-pct';
    cell.appendChild(isFinite(used) ? figure(String(Math.round(used * 100)), '%', null) : faintFigure('-'));
    return cell;
  }

  function meterText(cls, value) {
    var span = document.createElement('span');
    span.className = cls;
    span.textContent = String(value);
    return span;
  }

  // =====================================================================
  // Per-tab section builders.
  //
  // One contiguous marker-delimited block per tab. Each view's build
  // function (in dash_80_views.js, or in the view's own part for Traffic and
  // Models) composes its sections through viewSection, which draws the loading /
  // unavailable / incompatible / dead card for a section's source and calls
  // the builder only for a renderable record. Every builder:
  //   1. receives the record of the source it reads, as the host passed it;
  //   2. reads a query-backed tab's data through `queryView()` (adapter
  //      properties only, never raw JSON) and a GET-backed tab's through
  //      `rec.data` / `SOURCES[<name>].data` per the view's `sources`;
  //   3. wraps EVERY section that reads a `sources` entry other than the
  //      primary in `safeSection(SOURCES[<name>], build)`, so a secondary
  //      source's fault costs that section only -- renderActiveTab's
  //      try/catch replaces the whole tab and is the floor, not the plan;
  //   4. returns ONE node.
  // =====================================================================

