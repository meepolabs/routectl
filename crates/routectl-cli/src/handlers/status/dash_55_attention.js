  // ---- shared:attention ------------------------------------------------

  // The daemon's needs-attention list as it sent it: which conditions count,
  // their severity, wording, age, raw token and fix all come from the panel,
  // in the panel's order. The page adds only how long ago a cleared item
  // recovered, read against the panel's own as_of. Every string is set as
  // text. An item in any state but `recovered` is drawn as a full card; a
  // recovered one is a single faint line with nothing left to run.
  //
  // More than one view draws this list, so each passes its own id prefix:
  // item ids are `<prefix>-attention-<idKey(key)>`, and two views on one page
  // never share an id.
  var MINUTE_MS = 60000;

  function attentionSection(rec, idPrefix) {
    var items = attentionItems(rec);
    var head = attentionHead(attentionTally(rec.data.counts), false);
    var active = items.filter(function (item) { return item.state !== 'recovered'; });
    return attentionSectionWith(rec, idPrefix, head, active.length ? null : attentionClear());
  }

  // The section head every view draws over the list: the title, then the
  // daemon's active tally beside it. `zeroShown` draws a zero as the figure
  // 0; without it a zero draws nothing, for a view that says so in a line.
  function attentionHead(counts, zeroShown) {
    var head = sectionHead('Needs attention', null);
    head.appendChild(document.createTextNode(' '));
    head.appendChild(attentionCounts(counts, zeroShown));
    return head;
  }

  // The section shell a view heads its own way: `head`, then the list with
  // `lead`, when given, as its first line, so the lead and the recovered
  // lines under it share one spacing.
  function attentionSectionWith(rec, idPrefix, head, lead) {
    var items = attentionItems(rec);
    var wrap = document.createElement('div');
    wrap.className = 'ovsection attn';
    wrap.appendChild(head);
    if (lead || items.length) {
      wrap.appendChild(attentionList(lead, items, idPrefix, panelNowMs(rec)));
    }
    return wrap;
  }

  function attentionItems(rec) {
    var items = rec.data.items;
    if (!Array.isArray(items)) {
      throw new Error('attention payload carries no item list');
    }
    return items;
  }

  // The tally of what is active now, as the daemon counted it: one figure
  // and its state word per state that has any, each its own element in its
  // state color. Recovered items are listed below but are not part of it.
  function attentionCounts(counts, zeroShown) {
    var strip = document.createElement('span');
    strip.className = 'attn-counts';
    [['broken', counts.broken], ['degraded', counts.degraded]].forEach(function (c) {
      if (c[1] <= 0) { return; }
      if (strip.childNodes.length) { strip.appendChild(document.createTextNode(' ')); }
      strip.appendChild(attentionCount(c[0], c[1]));
    });
    if (zeroShown && !strip.childNodes.length) { strip.appendChild(attentionCount('none', 0)); }
    return strip;
  }

  function attentionCount(severity, n) {
    var part = document.createElement('span');
    part.className = 'attn-count attn-count--' + severity;
    part.setAttribute('data-severity', severity);
    part.appendChild(attentionText('span', 'attn-count-n', String(n)));
    if (n > 0) { part.appendChild(document.createTextNode(' ' + severity)); }
    return part;
  }

  function attentionClear() {
    var line = document.createElement('p');
    line.className = 'attn-clear';
    line.textContent = 'Nothing needs attention now.';
    return line;
  }

  function attentionList(lead, items, idPrefix, nowMs) {
    var list = document.createElement('div');
    list.className = 'attn-list';
    if (lead) { list.appendChild(lead); }
    var seen = Object.create(null);
    var worded = rowsSayTheirSeverity(items);
    items.forEach(function (item) {
      var id = uniqueItemId(idPrefix + '-attention-' + idKey(item.key), seen);
      list.appendChild(attentionItem(item, id, nowMs, worded));
    });
    return list;
  }

  // Whether the active rows must each say their severity: they hold more
  // than one, or one the head's tally does not count. When they all hold
  // one the tally counts, the tally names it once and no row repeats it.
  function rowsSayTheirSeverity(items) {
    var first = null;
    return items.some(function (item) {
      if (item.state === 'recovered') { return false; }
      var sev = String(item.severity);
      if (!Object.prototype.hasOwnProperty.call(SEVERITY_WORDS, sev)) { return true; }
      if (first === null) { first = sev; }
      return sev !== first;
    });
  }

  // One item, its own refresh unit: a selection inside its fix holds this
  // item alone, until it recovers, while the rest of the list keeps updating.
  // A recovered item keeps the same node and id, so a card that recovers
  // changes form in place rather than leaving the list and entering again.
  function attentionItem(item, id, nowMs, worded) {
    var row = markRefreshUnit(document.createElement('div'), id);
    row.id = id;
    if (item.state === 'recovered') { return recoveredLine(row, item, nowMs); }
    row.className = 'attn-item ' + ATTN_ENTER_CLASS + ' attn-item--' + String(item.severity);
    row.appendChild(attentionItemHead(item, worded));
    row.appendChild(attentionCause(item.cause, item.raw_token));
    if (item.fix) { row.appendChild(attentionFix(item.fix)); }
    if (item.remediation) { row.appendChild(attentionRemediation(item.remediation)); }
    return row;
  }

  // The cause in words. Its raw token (the same cause in machine form, kept
  // for a grep of the logs) is the line's tooltip only: it is not drawn and
  // not read aloud, so the item is spoken as its sentence.
  function attentionCause(cause, rawToken) {
    var line = attentionText('div', 'attn-cause', cause);
    if (hasRawToken(rawToken)) { line.title = String(rawToken); }
    return line;
  }

  function hasRawToken(token) {
    return token !== null && token !== undefined && token !== '';
  }

  // A raw token as visually hidden text, beside the line whose title it is.
  function rawTokenText(token) {
    var span = srOnlyText(' (' + token + ')');
    span.classList.add('raw-token');
    return span;
  }

  var ATTN_RECOVERED_CLASS = 'attn-item--recovered';

  // Whether `freshNode` is the recovered line of the item `oldNode` still
  // draws as active. Both are one item's refresh unit.
  function isRecovery(oldNode, freshNode) {
    return freshNode.classList.contains(ATTN_RECOVERED_CLASS) &&
      !oldNode.classList.contains(ATTN_RECOVERED_CLASS);
  }

  // Subject, what it was, and when it cleared, as one line of text: the
  // space and the dash between the parts are real text, shown and spoken
  // alike, so the age never reads as part of the cause.
  function recoveredLine(row, item, nowMs) {
    row.className = 'attn-item ' + ATTN_ENTER_CLASS + ' ' + ATTN_RECOVERED_CLASS;
    row.appendChild(attentionSubject('attn-subject', item));
    row.appendChild(document.createTextNode(' '));
    row.appendChild(attentionText('span', 'attn-cause', item.cause));
    row.appendChild(document.createTextNode(' - '));
    row.appendChild(attentionText('span', 'attn-recovered', recoveredText(item.recovered_at_ms, nowMs)));
    return row;
  }

  function attentionItemHead(item, worded) {
    var head = document.createElement('div');
    head.className = 'attn-head';
    var dot = document.createElement('span');
    dot.className = 'attn-dot';
    dot.setAttribute('aria-hidden', 'true');
    head.appendChild(dot);
    if (worded) { head.appendChild(attentionText('span', 'attn-sev', severityWord(item.severity))); }
    head.appendChild(attentionSubject('attn-subject', item));
    var link = attentionTargetLink(item.target);
    if (link) { head.appendChild(link); }
    return head;
  }

  // The fix is the line to run, so it is a copyable code element: Tab
  // reaches it, and Ctrl+A then Ctrl+C copy it.
  function attentionFix(fix) {
    var wrap = document.createElement('div');
    wrap.className = 'attn-fix';
    wrap.appendChild(attentionText('span', 'attn-label', 'Fix'));
    wrap.appendChild(copyableCode('attn-fix-code', fix));
    return wrap;
  }

  // A remediation is an instruction in words, not a line to run, so it is
  // drawn as plain text rather than as a copyable code element.
  function attentionRemediation(text) {
    var wrap = document.createElement('div');
    wrap.className = 'attn-fix attn-remediation';
    wrap.appendChild(attentionText('span', 'attn-label', 'Fix'));
    wrap.appendChild(attentionText('span', 'attn-remediation-text', text));
    return wrap;
  }

  // The item kinds whose subject is a name from the config: a seat, a pool,
  // a provider entry, a model or a lane (`entry#upstream`). Any other kind's
  // subject is words (a background job, the usage ledger) or a doctor
  // check's name.
  var ATTN_NAMED_KINDS = ['pool_empty', 'provider_failing', 'route_circuit_open',
    'request_limit_reached', 'model_not_loaded', 'account_unusable', 'account_parked',
    'account_refresh_failing', 'account_near_limit', 'account_overage', 'usage_poll_failing'];

  function attentionSubject(cls, item) {
    return ATTN_NAMED_KINDS.indexOf(item.kind) >= 0
      ? namedText('span', cls, item.subject)
      : attentionText('span', cls, item.subject);
  }

  var SEVERITY_WORDS = { broken: 'Broken', degraded: 'Degraded' };

  // An unknown severity still shows, as the daemon wrote it.
  function severityWord(severity) {
    var raw = String(severity);
    return Object.prototype.hasOwnProperty.call(SEVERITY_WORDS, raw) ? SEVERITY_WORDS[raw] : raw;
  }

  function attentionText(tag, cls, value) {
    var node = document.createElement(tag);
    node.className = cls;
    node.textContent = (value === null || value === undefined) ? '' : String(value);
    return node;
  }

  // A link to the view that shows the item's detail. Only a registered view
  // is linked; any other token gets no link rather than one to nowhere.
  function attentionTargetLink(target) {
    var view = (typeof target === 'string') ? viewFor(target) : null;
    if (!view) { return null; }
    var link = viewLink(view);
    link.className = 'attn-target';
    return link;
  }

  // Whole minutes since the item was first seen cleared, against the panel's
  // own clock, so client skew cannot move it.
  function recoveredText(recoveredAtMs, nowMs) {
    var at = Number(recoveredAtMs);
    if (recoveredAtMs === null || recoveredAtMs === undefined || !isFinite(at) || !isFinite(nowMs)) {
      return 'recovered';
    }
    var min = Math.floor(Math.max(0, nowMs - at) / MINUTE_MS);
    return min < 1 ? 'recovered under 1 min ago' : 'recovered ' + min + ' min ago';
  }

  // ---- end shared:attention --------------------------------------------
