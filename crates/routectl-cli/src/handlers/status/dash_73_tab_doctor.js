  // ---- tab:doctor ------------------------------------------------------

  // The report's severity vocabulary is a fixed triad. A token outside it
  // means the wire's meaning has moved, and an unknown severity cannot be
  // sorted into "a problem" or "fine" without guessing -- so the tab fails
  // closed on one rather than interpreting it. `LABELS.status` carries the
  // humanized text for exactly these three.
  var DOCTOR_SEVERITIES = { Pass: 1, Warn: 1, Fail: 1 };

  // The reachability verdicts the panel folds from each target's last settled
  // outcome, in the order their rows are listed. Same fail-closed posture as
  // the severities above.
  var REACHABILITY_TOKENS = ['reachable', 'degraded', 'unknown'];
  var REACH_LABELS = { reachable: 'Reachable', degraded: 'Degraded', unknown: 'Not used yet' };

  // The needs-attention part of the view, from the attention source: the
  // shared list under the shared head, which carries the daemon's own active
  // tally. It is the number the tab badge shows, so the view never shows a
  // second problem count beside it; the head alone says when nothing is
  // active, as the figure 0.
  function doctorAttentionSection(rec) {
    var counts = attentionTally(rec.data.counts);
    return attentionSectionWith(rec, 'doctor', doctorAttentionHead(counts), null);
  }

  function doctorAttentionHead(counts) {
    return markRefreshUnit(attentionHead(counts, true), 'attention-head');
  }

  // Whether the attention source holds a readable answer with nothing
  // active, or null while it holds none: its own section reports why.
  function attentionAllClear() {
    var rec = SOURCES.attention;
    if (stateCard(rec)) { return null; }
    try {
      var counts = attentionTally(rec.data.counts);
      return counts.broken + counts.degraded === 0;
    } catch (e) {
      return null;
    }
  }

  // The head over the report, and over the card the host draws in its place
  // while the report is loading or failing.
  var DOCTOR_REPORT_TITLE = 'Doctor report';

  // The doctor section FAILS CLOSED as a whole: an unrecognized severity
  // would have to be guessed at to be placed, and a diagnostic that guesses
  // is worse than one that says it cannot read the report. The section reads
  // one source, so its `safeSection` IS that posture -- the whole payload is
  // validated below before any part is built.
  //
  // Of the report's structured panels only the cache-marker counts render
  // here, as the numbers of their own passed check: the steady-state trim
  // panel is not a check with a verdict, and what each lane has learned is
  // the Models view's subject. Below the checks sit the daemon's live
  // capability-write failure counters, which say whether what it learns can
  // survive a restart.
  function buildDoctor(rec) {
    return safeSection(rec, buildDoctorLive);
  }

  function buildDoctorLive(rec) {
    var report = validatedReport(rec.data);
    var fails = findingsWith(report.findings, 'Fail');
    var warns = findingsWith(report.findings, 'Warn');
    var passes = findingsWith(report.findings, 'Pass');
    var attention = fails.concat(warns);
    var stack = tabStack();
    var lead = document.createElement('div');
    lead.className = 'ovsection';
    lead.appendChild(sectionHead(DOCTOR_REPORT_TITLE, null));
    lead.appendChild(doctorReach(rec.data.reachability));
    stack.appendChild(lead);
    if (attention.length) { stack.appendChild(doctorFindings(attention)); }
    else if (passes.length) { stack.appendChild(doctorAllClear(attentionAllClear() === false)); }
    else { stack.appendChild(doctorNoChecks()); }
    if (passes.length) { stack.appendChild(doctorPasses(passes, report.panels)); }
    stack.appendChild(doctorCapWrites(rec.data.capability_writes));
    return stack;
  }

  // Validate the WHOLE payload before a section is built, INCLUDING every
  // severity and reachability token: a value outside the known vocabulary is
  // not an additive change (those do not bump a version), so reading past it
  // would render a finding whose meaning this build does not know.
  function validatedReport(data) {
    var report = (data || {}).report;
    var reachability = (data || {}).reachability;
    if (!report || !Array.isArray(report.findings) || !Array.isArray(reachability)) {
      throw new Error('doctor payload does not carry a report and its reachability');
    }
    report.findings.forEach(function (f) {
      if (!f || !DOCTOR_SEVERITIES[f.status]) {
        throw new Error('doctor finding carries a severity this build cannot read');
      }
    });
    reachability.forEach(function (t) {
      if (!t || REACHABILITY_TOKENS.indexOf(t.reachability) < 0) {
        throw new Error('doctor reachability carries a verdict this build cannot read');
      }
    });
    return report;
  }

  // Server order is preserved WITHIN a severity (section, then name), so the
  // findings list reads failures first without resorting the report.
  function findingsWith(findings, status) {
    return findings.filter(function (f) { return f.status === status; });
  }

  // ---- doctor: reachability ------------------------------------------

  // The reachability rollup, which is the ONLY reachability reading on the
  // page: the per-target last outcome it folds is the Models view's subject, so
  // repeating those rows here would show the same fact twice.
  //
  // Each verdict is one lane's last settled client request since the daemon
  // started: the doctor dials nothing, and background capability probes
  // neither credit nor debit a lane. A lane stays `unknown` until a request
  // ends in success or in a failure that counts against its circuit, so a
  // lane that only ever saw a 400 still reads "not used yet". Where the
  // verdicts come from is the block's title and visually hidden text.
  var REACH_LEAD = 'Lanes since start';
  var REACH_SOURCE = 'from real traffic; Doctor sends no test requests';

  function doctorReach(reachability) {
    var block = markRefreshUnit(document.createElement('div'), 'reach');
    block.className = 'docreach';
    block.title = REACH_SOURCE;
    block.appendChild(docText('docreach-lead', REACH_LEAD));
    if (!reachability.length) {
      block.appendChild(docText('docreach-none', 'no lanes yet'));
    } else {
      block.appendChild(reachRows(reachability));
    }
    block.appendChild(srOnlyText(' (' + REACH_SOURCE + ')'));
    return block;
  }

  // One verdict per row, its count in a figure column; a verdict no lane
  // holds keeps its row at a faint zero, so the rows hold still as lanes move.
  function reachRows(reachability) {
    var list = document.createElement('div');
    list.className = 'docreach-list';
    REACHABILITY_TOKENS.forEach(function (token) {
      var n = reachability.filter(function (t) { return t.reachability === token; }).length;
      list.appendChild(docText('docreach-label', REACH_LABELS[token]));
      var v = docText('docreach-value', String(n));
      if (!n) { v.classList.add('mag-zero'); }
      list.appendChild(v);
    });
    return list;
  }

  // A zero count reads faint: no failures is the good state, so it must not
  // carry the failure color.
  function doctorCount(label, value, tone) {
    var cell = document.createElement('div');
    cell.className = 'doccount';
    cell.appendChild(docText('doccount-label', label));
    var v = docText('doccount-value', String(value));
    if (!value) { v.classList.add('mag-zero'); }
    else if (tone) { v.classList.add('doccount-value--' + tone); }
    cell.appendChild(v);
    return cell;
  }

  // ---- doctor: model problems ------------------------------------------

  // How many model problems the Models view lists: one per distinct cause
  // key over the raw lanes, which is one per cause line Models draws, so the
  // two views read one number from one models payload. A model with a
  // problem lane never collapses into the unused table, so every cause line
  // sits in the main one. One cause can cover several lanes and one model
  // several causes, and the Models tab badge counts lanes, so the lanes ride
  // beside the problems in the badge's own count. With no problem the line
  // is left out: the empty Models badge already says so.
  function doctorModelProblemsSection(rec) {
    var rows = rec.data.rows;
    if (!Array.isArray(rows)) { throw new Error('models payload carries no rows'); }
    var count = modelsCauseGroups(rows.filter(isPlainObject)).filter(function (group) {
      return group.key !== null;
    }).length;
    var lanes = modelProblemLanes(rows);
    if (count === 0 && lanes === 0) { return document.createDocumentFragment(); }
    var line = markRefreshUnit(document.createElement('div'), 'model-problems');
    line.className = 'docverdict-sub docmodels';
    line.appendChild(docText('docmodels-count', String(count)));
    line.appendChild(document.createTextNode(phrase(count, ' model problem', ' model problems')));
    if (lanes > 0) {
      line.appendChild(document.createTextNode(' ('));
      line.appendChild(docText('docmodels-lanes', String(lanes)));
      line.appendChild(document.createTextNode(phrase(lanes, ' lane)', ' lanes)')));
    }
    line.appendChild(document.createTextNode(' - '));
    line.appendChild(viewLink(viewFor('models')));
    return line;
  }

  // ---- doctor: findings + passes ---------------------------------------

  // The findings by kind, under the passed checks' kind names and in their
  // order; inside a kind, failures stay ahead of warnings.
  function doctorFindings(findings) {
    var wrap = markRefreshUnit(document.createElement('div'), 'findings');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead('Findings', null));
    var seen = Object.create(null);
    findingKindGroups(findings).forEach(function (group) {
      var list = doctorFindingKind(wrap, group.section);
      group.findings.forEach(function (f) {
        list.appendChild(doctorFinding(f, doctorItemId('doctor-finding', f, seen)));
      });
    });
    return wrap;
  }

  function findingKindGroups(findings) {
    var bySection = Object.create(null);
    var groups = [];
    findings.forEach(function (f) {
      var key = String(f.section);
      if (!bySection[key]) {
        bySection[key] = { section: key, findings: [] };
        groups.push(bySection[key]);
      }
      bySection[key].findings.push(f);
    });
    return inKindOrder(groups);
  }

  // One kind's heading and the list its finding cards go into.
  function doctorFindingKind(wrap, section) {
    var kind = document.createElement('section');
    kind.id = 'doctor-findings-' + idKey(section);
    kind.className = 'dockind';
    var head = document.createElement('h3');
    head.className = 'dockind-title';
    head.textContent = passKindLabel(section);
    kind.appendChild(head);
    var list = document.createElement('div');
    list.className = 'doclist';
    kind.appendChild(list);
    wrap.appendChild(kind);
    return list;
  }

  // A check's id comes from its own record, never its position: the lists
  // reorder as severities change, and a card matched by position would carry
  // a selection inside it over to another check. Section and name alone do
  // not identify a check (every config validation error shares them), so
  // the detail and the remediation join them; severity stays out, so a check
  // that turns from warning to failure keeps its card. Only byte-identical
  // records fall back to their order among themselves.
  function doctorItemId(prefix, f, seen) {
    var base = prefix + '-' + idKey(f.section) + '-' + idKey(f.name) + '-' + idKey(f.detail);
    if (f.remediation) { base += '-' + idKey(f.remediation); }
    return uniqueItemId(base, seen);
  }

  // One card per finding: the severity, what was checked, what was found, and
  // the remediation when the check carries one. A finding with no remediation
  // renders no empty slot for it.
  function doctorFinding(f, id) {
    var cardEl = document.createElement('div');
    cardEl.id = id;
    cardEl.className = 'docfinding' + (f.status === 'Fail' ? ' docfinding--fail' : '');
    cardEl.appendChild(doctorFindingHead(f));
    cardEl.appendChild(docText('docfinding-detail', f.detail));
    if (f.remediation) { cardEl.appendChild(doctorFix(f.remediation)); }
    return cardEl;
  }

  function doctorFindingHead(f) {
    var head = document.createElement('div');
    head.className = 'docfinding-head';
    head.appendChild(tokLabeled('status', 'status', f.status));
    head.appendChild(docCheckName('docfinding-name', f.section, f.name));
    return head;
  }

  function doctorFix(remediation) {
    var wrap = document.createElement('div');
    wrap.className = 'docfix';
    wrap.appendChild(docText('docfix-label', 'Fix'));
    wrap.appendChild(remediationText(remediation));
    return wrap;
  }

  // A remediation is prose that quotes commands in backticks. Each quoted
  // span is drawn as a copyable code element without its backticks, so a copy
  // carries the bare command; the payload text itself is left as sent. A
  // stray or empty backtick pair is not a quote this can trust, so such a
  // remediation is drawn as the plain text it is.
  function remediationText(remediation) {
    var span = document.createElement('span');
    span.className = 'docfix-text';
    var parts = String(remediation).split('`');
    var quoted = parts.length % 2 === 1 &&
      parts.every(function (part, i) { return i % 2 === 0 || part !== ''; });
    if (!quoted) {
      span.textContent = String(remediation);
      return span;
    }
    parts.forEach(function (part, i) {
      if (i % 2) { span.appendChild(copyableCode('docfix-code', part)); }
      else if (part) { span.appendChild(document.createTextNode(part)); }
    });
    return span;
  }

  // The passing checks stay reachable (data floor) behind a default-closed
  // disclosure: they are the report's bulk and none of them is something to
  // act on, so they must not push the findings off the screen. Inside, one
  // closed line per check kind with its count; a kind opens to its checks.
  function doctorPasses(passes, panels) {
    var wrap = markRefreshUnit(document.createElement('div'), 'passes');
    wrap.className = 'card';
    var kinds = document.createElement('div');
    kinds.className = 'docpass-kinds';
    var cacheCounts = cacheMarkerCounts(panels);
    passKindGroups(passes).forEach(function (group) {
      kinds.appendChild(group.section === PRICES_SECTION
        ? doctorPricesLine(group)
        : doctorPassKind(group, cacheCounts));
    });
    wrap.appendChild(buildExpander('doctor-passes',
      countText(passes.length, ' check passed', ' checks passed'), kinds));
    return wrap;
  }

  // Each report section's name on the page, in the order the kinds of
  // findings and of passed checks are listed: the order `routectl doctor`
  // prints its sections in. A section this table does not name is listed
  // after these under its own token.
  var PASS_KINDS = [
    ['inventory', 'Providers'],
    ['version', 'Config version'],
    ['config', 'Config'],
    ['auth', 'Logins'],
    ['pools', 'Seat pools'],
    ['seats', 'Stored seats'],
    ['secrets', 'Stored secrets'],
    ['probe', 'Reachability'],
    ['capability', 'Capabilities'],
    ['pricing', 'Prices'],
    ['knobs', 'Output limits'],
    ['tuning', 'Tuning'],
    ['cache', 'Prompt cache']
  ];

  function passKindRank(section) {
    for (var i = 0; i < PASS_KINDS.length; i++) {
      if (PASS_KINDS[i][0] === section) { return i; }
    }
    return PASS_KINDS.length;
  }

  function passKindLabel(section) {
    var rank = passKindRank(section);
    return rank < PASS_KINDS.length ? PASS_KINDS[rank][1] : String(section);
  }

  // A check that speaks for its whole kind rather than for one model, by
  // section: it leads its kind instead of sorting among the model names.
  var PASS_KIND_LEADS = { pricing: 'price tables' };

  function passLeadsKind(section, p) {
    return Object.prototype.hasOwnProperty.call(PASS_KIND_LEADS, section) &&
      String(p.name) === PASS_KIND_LEADS[section];
  }

  // The passes by section, each section's checks by sentence: a sentence
  // several checks share is one entry naming them all. A finding carries no
  // message key, so a sentence is its exact detail text and the subject is
  // its separate name; the detail is never cut apart, so a sentence that
  // names its own subject stays one entry per check. Sentences and names keep
  // the report's order, a kind's lead check (PASS_KIND_LEADS) first; sections
  // sort by PASS_KINDS, unknown ones after in the report's order.
  function passKindGroups(passes) {
    var leads = passes.filter(function (p) { return passLeadsKind(String(p.section), p); });
    var rest = passes.filter(function (p) { return !passLeadsKind(String(p.section), p); });
    var bySection = Object.create(null);
    var groups = [];
    leads.concat(rest).forEach(function (p) {
      var key = String(p.section);
      var group = bySection[key];
      if (!group) {
        group = { section: key, count: 0, sentences: [], bySentence: Object.create(null) };
        bySection[key] = group;
        groups.push(group);
      }
      group.count += 1;
      var detail = String(p.detail);
      var sentence = group.bySentence[detail];
      if (!sentence) {
        sentence = { section: key, detail: detail, names: [] };
        group.bySentence[detail] = sentence;
        group.sentences.push(sentence);
      }
      sentence.names.push(String(p.name));
    });
    return inKindOrder(groups);
  }

  // Groups keyed by `section`, sorted by PASS_KINDS, unknown sections after
  // in the order they came.
  function inKindOrder(groups) {
    return groups.map(function (g, i) { return { group: g, at: i }; }).sort(function (a, b) {
      return (passKindRank(a.group.section) - passKindRank(b.group.section)) || (a.at - b.at);
    }).map(function (x) { return x.group; });
  }

  function doctorPassKind(group, cacheCounts) {
    var list = document.createElement('div');
    list.className = 'docpass-list';
    var seen = Object.create(null);
    group.sentences.forEach(function (sentence) {
      var base = 'doctor-pass-' + idKey(group.section) + '-' + idKey(sentence.detail);
      var id = uniqueItemId(base, seen);
      list.appendChild(cacheCounts && isCacheMarkersEntry(group.section, sentence)
        ? doctorCacheMarkersEntry(sentence, cacheCounts, id)
        : doctorPassEntry(sentence, id));
    });
    var det = buildExpander('doctor-passes-' + idKey(group.section),
      passKindLabel(group.section), list);
    det.className = 'docpass-kind';
    var sum = det.querySelector('summary');
    sum.appendChild(document.createTextNode(' '));
    sum.appendChild(docText('docpass-count', String(group.count)));
    return det;
  }

  // Every check's name starts at one left edge. A single check is one row:
  // its name, then its sentence. A sentence several checks share is said once,
  // as a muted sub-heading, with the names that share it one per row under it.
  function doctorPassEntry(sentence, id) {
    var entry = document.createElement('div');
    entry.id = id;
    if (sentence.names.length > 1) {
      entry.className = 'docpass docpass--shared';
      var head = document.createElement('p');
      head.className = 'docpass-detail docpass-sentence';
      head.textContent = sentence.detail;
      entry.appendChild(head);
      sentence.names.forEach(function (name) {
        entry.appendChild(docCheckName('docpass-name', sentence.section, name));
      });
    } else {
      entry.className = 'docpass';
      entry.appendChild(docCheckName('docpass-name', sentence.section, sentence.names[0]));
      entry.appendChild(docText('docpass-detail', sentence.detail));
    }
    return entry;
  }

  // ---- doctor: the prices line -----------------------------------------

  // The passed price checks say per model what Config's Models table shows
  // as rows, so they are one line pointing there: how many models were
  // checked, and the link. A price check that warns or fails is a finding,
  // listed with the findings above like any other.
  var PRICES_SECTION = 'pricing';

  function doctorPricesLine(group) {
    var models = 0;
    group.sentences.forEach(function (sentence) {
      sentence.names.forEach(function (name) {
        if (!passLeadsKind(group.section, { name: name })) { models += 1; }
      });
    });
    var line = document.createElement('p');
    line.id = 'doctor-passes-' + idKey(group.section);
    line.className = 'docpass-line';
    line.appendChild(docText('docpass-line-name', passKindLabel(group.section)));
    line.appendChild(document.createTextNode(': '));
    line.appendChild(docText('docpass-line-text',
      models + phrase(models, ' model', ' models') + ' checked'));
    var config = viewFor('config');
    if (config) {
      line.appendChild(document.createTextNode(' - '));
      line.appendChild(viewLink(config));
    }
    return line;
  }

  // ---- doctor: check names ---------------------------------------------

  // A check's name is a name from the config (a provider entry, a seat, a
  // pool, a model nickname) in the sections that check one each, set in
  // monospace like every config name on the page; a check named in words
  // stays in the sans. Tuning and cache-lane checks lead with a word ("model
  // opus", "lane anthropic#a sonnet"): the word stays sans.
  var DOC_NAMED_SECTIONS = ['inventory', 'config', 'auth', 'pools', 'seats', 'probe',
    'pricing', 'knobs', 'tuning', 'cache'];
  var DOC_WORD_NAMES = ['config schema', 'validation', 'legacy folder', 'reload',
    'leftover catalog files', 'oauth credentials', 'price tables', 'cache markers',
    'unobservable providers', 'converse providers'];
  var DOC_NAME_LEADS = ['parked seat ', 'unusable seat ', 'provider ', 'model ', 'lane '];

  function docCheckName(cls, section, name) {
    var text = String(name);
    if (DOC_NAMED_SECTIONS.indexOf(String(section)) < 0 || DOC_WORD_NAMES.indexOf(text) >= 0 ||
        text === '') {
      return docText(cls, text);
    }
    var node = document.createElement('span');
    node.className = cls;
    var lead = DOC_NAME_LEADS.filter(function (w) {
      return text.indexOf(w) === 0 && text.length > w.length;
    })[0];
    node.appendChild(lead ? wordsThenName(lead, text.slice(lead.length)) : cfgName(text));
    return node;
  }

  // ---- doctor: cache-marker counts -------------------------------------

  // The cache-marker check is found by its section and name, never by its
  // sentence, and its numbers come from the report's `cache_markers` panel
  // alone. The panel is used only when it reads as evaluated with whole,
  // non-negative counts whose verdicts add up to the lanes evaluated;
  // anything else (an older daemon without it, an unreadable ledger, a
  // malformed or inconsistent panel) leaves the check as its sentence.
  var CACHE_MARKERS_CHECK = { section: 'cache', name: 'cache markers' };
  var CACHE_MARKER_ROWS = [
    ['ignoring', 'Markers sent with no cache activity'],
    ['clear', 'With cache activity'],
    ['insufficient', 'Too few turns to judge']
  ];
  var CACHE_MARKERS_TRUNCATED = 'More lanes were not evaluated';

  function isCacheMarkersEntry(section, sentence) {
    return section === CACHE_MARKERS_CHECK.section && sentence.names.length === 1 &&
      sentence.names[0] === CACHE_MARKERS_CHECK.name;
  }

  function isWholeCount(v) {
    return typeof v === 'number' && isFinite(v) && v >= 0 && Math.floor(v) === v;
  }

  function cacheMarkerCounts(panels) {
    var cm = isPlainObject(panels) ? panels.cache_markers : null;
    if (!isPlainObject(cm) || cm.state !== 'evaluated') { return null; }
    var keys = ['window_hours', 'lanes_evaluated'].concat(CACHE_MARKER_ROWS.map(function (r) {
      return r[0];
    }));
    if (!keys.every(function (k) { return isWholeCount(cm[k]); })) { return null; }
    if (typeof cm.truncated !== 'boolean') { return null; }
    var sum = CACHE_MARKER_ROWS.reduce(function (acc, r) { return acc + cm[r[0]]; }, 0);
    return sum === cm.lanes_evaluated ? cm : null;
  }

  // The check's name, then its counts as a label and number list; the lanes
  // line carries the window. A muted line says when the window held more
  // lanes than were evaluated.
  function doctorCacheMarkersEntry(sentence, cm, id) {
    var entry = document.createElement('div');
    entry.id = id;
    entry.className = 'docpass';
    entry.appendChild(docText('docpass-name', sentence.names[0]));
    var counts = document.createElement('div');
    counts.className = 'doccache';
    var list = document.createElement('div');
    list.className = 'doccache-list';
    cacheMarkerRow(list, 'Lanes evaluated, last ' + cm.window_hours + ' h', cm.lanes_evaluated);
    CACHE_MARKER_ROWS.forEach(function (r) { cacheMarkerRow(list, r[1], cm[r[0]]); });
    counts.appendChild(list);
    if (cm.truncated) { counts.appendChild(docText('doccache-note', CACHE_MARKERS_TRUNCATED)); }
    entry.appendChild(counts);
    return entry;
  }

  function cacheMarkerRow(list, label, value) {
    list.appendChild(docText('doccache-label', label));
    var v = docText('doccache-value', String(value));
    if (!value) { v.classList.add('mag-zero'); }
    list.appendChild(v);
  }

  // No check to act on, titled for the checks alone: the needs-attention
  // list above can still carry items the checks do not cover. While it
  // does, the checks' all-clear is one quiet line, so it never outweighs
  // that list. The count is left to the passes disclosure right below.
  function doctorAllClear(isAttentionActive) {
    if (isAttentionActive) { return doctorChecksLine(); }
    return emptyCard('Every check passed', null);
  }

  function doctorChecksLine() {
    var line = document.createElement('p');
    line.className = 'docverdict-sub docchecks';
    line.textContent = 'No check reported a problem.';
    return line;
  }

  // A report with no check at all: nothing is known to be wrong, and nothing
  // has been verified either. Said in those words rather than as an all-clear.
  function doctorNoChecks() {
    return emptyCard('No checks reported',
      'Nothing is known to be wrong, and nothing is confirmed healthy.');
  }

  // ---- doctor: capability-write counters -------------------------------

  // Three counters, never summed: a full channel is load, a write error is a
  // store fault, an unavailable writer is teardown -- each sends an operator
  // somewhere different. All three at zero is one quiet line; once any is
  // not, the counters show with what that means. A zero reads faint; a
  // nonzero one carries the attention tone, because any of them means a
  // learned verdict may not survive a restart.
  var CAP_WRITE_COUNTERS = [
    ['capability_events_dropped_full', 'Dropped (channel full)'],
    ['write_errors', 'Write errors'],
    ['capability_writer_unavailable', 'Writer unavailable']
  ];

  function doctorCapWrites(writes) {
    var w = writes || {};
    var failed = CAP_WRITE_COUNTERS.some(function (c) { return num0(w[c[0]]) > 0; });
    if (!failed) {
      var line = markRefreshUnit(document.createElement('p'), 'Capability writes');
      line.className = 'docverdict-sub doccapwrites';
      line.textContent = 'Capability writes: no failures since start';
      return line;
    }
    var row = document.createElement('div');
    row.className = 'doccounts';
    CAP_WRITE_COUNTERS.forEach(function (c) {
      row.appendChild(doctorCount(c[1], num0(w[c[0]]), 'bad'));
    });
    return card('Capability writes', 'A learned verdict may not survive a restart', row);
  }

  function docText(cls, value) {
    var span = document.createElement('span');
    span.className = cls;
    span.textContent = (value === null || value === undefined || value === '')
      ? '-' : String(value);
    return span;
  }
  // ---- end tab:doctor --------------------------------------------------
