  // ---- a list beside one detail pane -------------------------------------

  // A list of items, each a native button, beside ONE pane holding the
  // detail of the picked item (dash_list_pane.css draws them side by side,
  // and one under the other on a narrow window or at large text). The ids:
  //
  //   <id>                      the list
  //   <id>-item-<idKey(key)>    an item's button
  //   <id>-detail               the pane
  //   <id>-detail-title         the pane's heading
  //
  // Only the picked button is a tab stop and carries aria-current; Up, Down,
  // Home and End move focus along the list without picking, and Enter or
  // Space picks the focused item (onListKey, onListPick).
  // A render never announces, focuses, scrolls or animates: those belong to
  // the pick alone, so a refresh redraws the same pane in place.
  //
  //   spec.id           the list id, a literal unique on the page
  //   spec.label        the list's accessible name
  //   spec.items        the items, in the view's order
  //   spec.itemKey      item -> its key: non-empty, unique and stable, never
  //                     a position or a count
  //   spec.itemLabel    item -> the text naming it (the pane's heading)
  //   spec.buildTitle   optional, item -> the heading's node, whose text is
  //                     its itemLabel (an id drawn with its break points)
  //   spec.selectedKey  the key last picked, or null; an absent key shows
  //                     the first item
  //   spec.buildRow     item -> { name, side, sub }: the button's name node,
  //                     an optional node at its end and an optional second
  //                     line, each read as the button's description
  //   spec.buildPane    item -> the pane's content under its heading
  //   spec.itemLead     optional, item -> nodes drawn before its button as
  //                     list entries of their own (a heading, a cause line)
  //   spec.itemClass    optional, item -> a class for its button, or null
  //   spec.held         optional, a node standing for items not drawn yet:
  //                     it ends the list as an entry of its own, and the
  //                     pane holds the item's heading over the loading form
  //                     until those items are drawn (shown beside the list,
  //                     hidden while stacked: dash_list_pane.css)
  function listPane(spec) {
    var keyed = spec.items.map(function (item) { return { row: item, key: spec.itemKey(item) }; });
    checkRowKeys(spec.id, keyed);
    var shown = listPaneShown(keyed, spec.selectedKey);
    var grid = document.createElement('div');
    grid.className = 'lp';
    var list = document.createElement('ul');
    list.id = spec.id;
    list.className = 'lp-list';
    list.setAttribute('role', 'list');
    list.setAttribute('aria-label', spec.label);
    keyed.forEach(function (k) {
      (spec.itemLead ? spec.itemLead(k.row) : []).forEach(function (node) {
        list.appendChild(listPaneEntry('lp-head', node));
      });
      var cls = spec.itemClass ? spec.itemClass(k.row) : null;
      var button = listPaneButton(spec, k, k === shown, cls);
      list.appendChild(listPaneEntry('lp-entry', button));
    });
    if (spec.held) { list.appendChild(listPaneEntry('lp-held', spec.held)); }
    grid.appendChild(list);
    if (shown) {
      grid.appendChild(listPaneDetail(spec, shown.row));
      listPaneHoldFocus(spec.id, spec.id + '-item-' + idKey(shown.key));
    }
    return grid;
  }

  // A redraw that drops the focused entry leaves focus on the page body.
  // When focus was inside the list as the redraw began, it goes back to the
  // shown item's button once the new list is in place; focus anywhere else
  // is left where it is. The check runs after the morph, which is
  // synchronous in the same task as this build.
  function listPaneHoldFocus(listId, buttonId) {
    var list = el(listId);
    var active = document.activeElement;
    if (!list || !active || !list.contains(active)) { return; }
    Promise.resolve().then(function () {
      var now = document.activeElement;
      if (now && now !== document.body) { return; }
      var button = el(buttonId);
      if (button) { button.focus({ preventScroll: true }); }
    });
  }

  // The entry whose item the pane shows: the picked key while it is listed,
  // else the first item. The picked key itself is left as it is.
  function listPaneShown(keyed, selectedKey) {
    for (var i = 0; i < keyed.length; i++) {
      if (keyed[i].key === selectedKey) { return keyed[i]; }
    }
    return keyed.length ? keyed[0] : null;
  }

  function listPaneEntry(cls, node) {
    var li = document.createElement('li');
    li.className = cls;
    li.appendChild(node);
    return li;
  }

  // One item's button. Its name is the row's name node alone; the side
  // node and the second line describe it.
  function listPaneButton(spec, k, isShown, cls) {
    var id = spec.id + '-item-' + idKey(k.key);
    var row = spec.buildRow(k.row);
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = id;
    btn.className = 'lp-item' + (cls ? ' ' + cls : '');
    btn.tabIndex = isShown ? 0 : -1;
    btn.setAttribute('aria-controls', spec.id + '-detail');
    if (isShown) { btn.setAttribute('aria-current', 'true'); }
    setAction(btn, 'pick', k.key);
    btn.appendChild(listPanePart('lp-name', id + '-name', row.name));
    btn.setAttribute('aria-labelledby', id + '-name');
    var described = [];
    [['lp-side', row.side], ['lp-sub', row.sub]].forEach(function (part) {
      if (!part[1]) { return; }
      var partId = id + '-' + part[0].slice(3);
      btn.appendChild(listPanePart(part[0], partId, part[1]));
      described.push(partId);
    });
    if (described.length) { btn.setAttribute('aria-describedby', described.join(' ')); }
    return btn;
  }

  function listPanePart(cls, id, node) {
    var span = document.createElement('span');
    span.className = cls;
    span.id = id;
    span.appendChild(node);
    return span;
  }

  // The pane: a region named by its heading, the heading focusable so a
  // pick on a narrow window can move focus to it. On a wide window it
  // scrolls on its own, so it is a tab stop too. While the list is held the
  // pane is the same box with the loading form under its heading, so beside
  // the list the content that replaces the form lands without moving the
  // box or the heading; stacked, the held pane is not displayed.
  function listPaneDetail(spec, item) {
    var pane = document.createElement('section');
    pane.id = spec.id + '-detail';
    pane.className = 'lp-detail card' + (spec.held ? ' lp-detail--held' : '');
    if (spec.held) { pane.setAttribute('aria-busy', 'true'); }
    pane.tabIndex = 0;
    pane.setAttribute('aria-labelledby', spec.id + '-detail-title');
    var title = document.createElement('h3');
    title.id = spec.id + '-detail-title';
    title.className = 'lp-title';
    title.tabIndex = -1;
    if (spec.buildTitle) { title.appendChild(spec.buildTitle(item)); }
    else { title.textContent = spec.itemLabel(item); }
    pane.appendChild(title);
    if (spec.held) { appendSkeleton(pane); }
    else { pane.appendChild(spec.buildPane(item)); }
    return pane;
  }

  // ---- picking and moving along a list -----------------------------------

  // Below this width (the page's own em, so larger text stacks sooner) the
  // pane sits under the list; dash_list_pane.css stacks at the same width.
  var LIST_PANE_STACKED = '(max-width: 56em)';
  var LIST_PANE_FADE = 'lp-fade';

  // The `pick` action: remember the key, redraw the view through the one
  // render path, then show the change. On a wide window the pane is in view
  // beside the list, so the pick is announced and the pane fades in from
  // its top; on a narrow one the pane is scrolled to and its heading takes
  // focus, which a screen reader reads, so nothing is announced. A pane not
  // displayed (held while stacked) counts as none: the pick moves the list's
  // mark alone, and the list's loading entry already says what is pending.
  function onListPick(node, key) {
    var list = node.closest('.lp-list');
    if (!list) { return; }
    setPicked(list.id, key);
    // A refresh leaves a section holding a text selection as it is
    // (morphPanel); a pick is the operator moving on, so the selection goes.
    window.getSelection().removeAllRanges();
    // A pick shows another item, not a moved reading: nothing is marked
    // as changed in this paint.
    paintedView = null;
    renderActiveTab();
    var pane = el(list.id + '-detail');
    var title = el(list.id + '-detail-title');
    if (!pane || !title || !pane.offsetParent) { return; }
    pane.scrollTop = 0;
    pane.classList.remove(LIST_PANE_FADE);
    void pane.offsetWidth;
    pane.classList.add(LIST_PANE_FADE);
    if (window.matchMedia(LIST_PANE_STACKED).matches) {
      pane.scrollIntoView({ block: 'start' });
      title.focus({ preventScroll: true });
      return;
    }
    el('pick-announce').textContent = 'Details for ' + title.textContent;
  }

  // Up and Down move focus to the next and previous item, Home and End to
  // the first and last: focus only, the pane keeps what was picked. Enter
  // and Space pick the focused item, once: the button's own click (Enter's
  // on key down, Space's on key up) is held back and the pick clicked here.
  // A held key repeats its key down; only the first one picks, so a held
  // key announces once and every repeat is still held back from scrolling.
  function onListKey(e) {
    var target = e.target;
    if (!target || typeof target.closest !== 'function' || e.altKey || e.ctrlKey || e.metaKey) { return; }
    var item = target.closest('.lp-item');
    var list = item && item.closest('.lp-list');
    if (!list) { return; }
    if (e.type === 'keyup') {
      if (e.key === ' ') { e.preventDefault(); }
      return;
    }
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      if (!e.repeat) { item.click(); }
      return;
    }
    var items = Array.prototype.slice.call(list.querySelectorAll('.lp-item'));
    var at = items.indexOf(item);
    var next = -1;
    if (e.key === 'ArrowDown') { next = Math.min(at + 1, items.length - 1); }
    else if (e.key === 'ArrowUp') { next = Math.max(at - 1, 0); }
    else if (e.key === 'Home') { next = 0; }
    else if (e.key === 'End') { next = items.length - 1; }
    if (next < 0) { return; }
    e.preventDefault();
    items[next].focus();
  }
