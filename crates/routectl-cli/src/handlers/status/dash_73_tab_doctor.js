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

  // The needs-attention part of the view: the list Now draws, under this
  // view's id prefix. Its head carries the number the tab badge shows, so the
  // view never shows a second problem count beside it.
  function doctorAttentionSection(rec) {
    var section = attentionSection(rec, 'doctor');
    markRefreshUnit(section.querySelector('.card-head'), 'attention-head');
    return section;
  }

  // ---- doctor: the report ----------------------------------------------

  // The report FAILS CLOSED as a whole: an unrecognized severity would have
  // to be guessed at to be placed, and a diagnostic that guesses is worse
  // than one that says it cannot read the report. Three sections are drawn
  // from it (the findings, the card's own rows, the capability-write
  // failures). The card's rows are always drawn, so they say why a report
  // cannot be read; the other two are then left out.
  //
  // The report's structured panel, the capability matrix, does not render
  // here: what each lane has learned is the Models view's subject.
  var DOCTOR_REPORT_TITLE = 'Doctor report';

  // The doctor payload when it can be read whole, or null.
  function readableDoctor() {
    var rec = SOURCES.doctor;
    if (stateCard(rec)) { return null; }
    try {
      validatedReport(rec.data);
      return rec.data;
    } catch (e) {
      return null;
    }
  }

  function hasDoctorFindings() {
    var data = readableDoctor();
    return !!data && doctorProblems(data.report).length > 0;
  }

  // The failures, then the warnings.
  function doctorProblems(report) {
    return findingsWith(report.findings, 'Fail').concat(findingsWith(report.findings, 'Warn'));
  }

  function doctorFindingsSection(rec) {
    return doctorFindings(doctorProblems(validatedReport(rec.data)));
  }

  // The card over `sections`, the hosted sections whose rows it holds. Each
  // row is a refresh unit of its own and the card is none, so a selection in
  // one row leaves the others updating. With every section still waiting for
  // its first answer the card is not drawn.
  function doctorReportCard(sections) {
    var shell = document.createElement('div');
    shell.id = 'doctor-report';
    shell.className = 'card';
    shell.hidden = sections.every(function (section) { return section.hidden; });
    shell.appendChild(markRefreshUnit(sectionHead(DOCTOR_REPORT_TITLE, null), 'report-head'));
    var body = document.createElement('div');
    body.className = 'docrows';
    sections.forEach(function (section) { body.appendChild(section); });
    shell.appendChild(body);
    return shell;
  }

  // Rows of the card, one fact each: `key` names the row, and `hint`, when
  // given, is its name's title and hidden text.
  function doctorRows(rows) {
    var list = buildDefList(rows.map(function (row) { return [row.label, row.value, row.hint]; }));
    rows.forEach(function (row, i) {
      var line = markRefreshUnit(list.childNodes[i], 'row-' + row.key);
      line.id = 'doctor-row-' + row.key;
    });
    return list;
  }

  function doctorReportRows(rec) {
    var report = validatedReport(rec.data);
    var rows = [
      { key: 'checks', label: 'Checks', value: doctorChecks(report.findings) },
      { key: 'lanes', label: REACH_LEAD, value: doctorReach(rec.data.reachability), hint: REACH_SOURCE }
    ];
    if (!hasWriteFailures(rec.data)) {
      rows.push({ key: 'writes', label: CAP_WRITES_TITLE, value: 'No failures since start' });
    }
    return doctorRows(rows);
  }

  // How many of the report's checks passed, opening to them. A report with
  // no check at all is said in words rather than as an all-clear: nothing is
  // known to be wrong, and nothing has been verified either.
  function doctorChecks(findings) {
    var passes = findingsWith(findings, 'Pass');
    if (passes.length) { return doctorPasses(passes, findings.length); }
    return findings.length ? 'No check passed' : doctorNoChecks();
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
  // verdicts come from is the row name's title and visually hidden text.
  var REACH_LEAD = 'Lanes since start';
  var REACH_SOURCE = 'from real traffic; Doctor sends no test requests';

  function doctorReach(reachability) {
    return reachability.length ? reachRows(reachability) : 'No lanes yet';
  }

  // One verdict per row, its count in a figure column; a verdict no lane
  // holds keeps its row at a faint zero, so the rows hold still as lanes move.
  function reachRows(reachability) {
    var list = document.createElement('div');
    list.className = 'docreach';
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

  var MODEL_PROBLEMS_TITLE = 'Model problems';

  // How many model problems the Models view lists: one per distinct cause
  // key over the raw lanes, which is one per cause line Models draws, so the
  // two views read one number from one models payload. A model with a
  // problem lane never collapses into the unused table, so every cause line
  // sits in the main one. One cause can cover several lanes and one model
  // several causes, and the Models tab badge counts lanes, so the lanes ride
  // beside the problems in the badge's own count. With no problem the row
  // is left out: the empty Models badge already says so.
  function doctorModelProblemsSection(rec) {
    var rows = rec.data.rows;
    if (!Array.isArray(rows)) { throw new Error('models payload carries no rows'); }
    var count = modelsCauseGroups(rows.filter(isPlainObject)).filter(function (group) {
      return group.key !== null;
    }).length;
    var lanes = modelProblemLanes(rows);
    if (count === 0 && lanes === 0) { return document.createDocumentFragment(); }
    var words = document.createDocumentFragment();
    words.append(docText('docmodels-count', String(count)));
    if (lanes > 0) {
      words.append(' (', docText('docmodels-lanes', String(lanes)), phrase(lanes, ' lane)', ' lanes)'));
    }
    return doctorCountRow('models', MODEL_PROBLEMS_TITLE, 'docmodels', words, viewLink(viewFor('models')));
  }

  // One row counting something listed elsewhere: the count in `words`, and
  // the link to the list.
  function doctorCountRow(key, label, cls, words, link) {
    var value = document.createElement('div');
    value.className = 'docvalue ' + cls;
    var said = document.createElement('span');
    said.append(words);
    value.append(said, ' ', link);
    return doctorRows([{ key: key, label: label, value: value }]);
  }

  // ---- doctor: findings + passes ---------------------------------------

  var FINDINGS_TITLE = 'Findings';

  // The findings by kind, under the passed checks' kind names and in their
  // order; inside a kind, failures stay ahead of warnings.
  function doctorFindings(findings) {
    var wrap = markRefreshUnit(document.createElement('div'), 'findings');
    wrap.className = 'ovsection';
    wrap.appendChild(sectionHead(FINDINGS_TITLE, null));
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
  function doctorPasses(passes, total) {
    var kinds = document.createElement('div');
    kinds.className = 'docpass-kinds';
    passKindGroups(passes).forEach(function (group) {
      kinds.appendChild(group.section === PRICES_SECTION
        ? doctorPricesLine(group)
        : doctorPassKind(group));
    });
    return buildExpander('doctor-passes', passedText(passes.length, total), kinds);
  }

  function passedText(passed, total) {
    if (passed < total) { return passed + ' of ' + total + ' checks passed'; }
    return (total > 1 ? 'All ' : '') + countText(total, ' check passed', ' checks passed');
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
    ['tuning', 'Tuning']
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

  // The passes by section, each section's checks by sentence: a sentence
  // several checks share is one entry naming them all. A finding carries no
  // message key, so a sentence is its exact detail text and the subject is
  // its separate name; the detail is never cut apart, so a sentence that
  // names its own subject stays one entry per check. Sentences and names keep
  // the report's order; sections sort by PASS_KINDS, unknown ones after in the
  // report's order.
  function passKindGroups(passes) {
    var bySection = Object.create(null);
    var groups = [];
    passes.forEach(function (p) {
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

  function doctorPassKind(group) {
    var list = document.createElement('div');
    list.className = 'docpass-list';
    var seen = Object.create(null);
    group.sentences.forEach(function (sentence) {
      var base = 'doctor-pass-' + idKey(group.section) + '-' + idKey(sentence.detail);
      var id = uniqueItemId(base, seen);
      list.appendChild(doctorPassEntry(sentence, id));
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

  // The prices section's one check that speaks for the tables, not for a
  // model, so it is not counted.
  var PRICES_TABLES_CHECK = 'price tables';

  function doctorPricesLine(group) {
    var models = 0;
    group.sentences.forEach(function (sentence) {
      sentence.names.forEach(function (name) {
        if (name !== PRICES_TABLES_CHECK) { models += 1; }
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
  // stays in the sans. Tuning checks lead with a word ("model opus"): the
  // word stays sans.
  var DOC_NAMED_SECTIONS = ['inventory', 'config', 'auth', 'pools', 'seats', 'probe',
    'pricing', 'knobs', 'tuning'];
  var DOC_WORD_NAMES = ['config schema', 'validation', 'legacy folder', 'reload',
    'leftover catalog files', 'oauth credentials', 'price tables'];
  var DOC_NAME_LEADS = ['parked seat ', 'unusable seat ', 'provider ', 'model '];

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

  function doctorNoChecks() {
    var said = document.createElement('div');
    said.appendChild(attentionText('p', 'docnone', 'No checks reported'));
    said.appendChild(attentionText('p', 'docnone docnone-why',
      'Nothing is known to be wrong, and nothing is confirmed healthy.'));
    return said;
  }

  // ---- doctor: capability-write counters -------------------------------

  // Three counters, never summed: a full channel is load, a write error is a
  // store fault, an unavailable writer is teardown -- each sends an operator
  // somewhere different. All three at zero is one row of the report; once any
  // is not, the counters show in a card of their own with what that means. A
  // zero reads faint; a nonzero one carries the attention tone, because any
  // of them means a learned verdict may not survive a restart.
  var CAP_WRITES_TITLE = 'Capability writes';
  var CAP_WRITE_COUNTERS = [
    ['capability_events_dropped_full', 'Dropped (channel full)'],
    ['write_errors', 'Write errors'],
    ['capability_writer_unavailable', 'Writer unavailable']
  ];

  function hasWriteFailures(data) {
    var writes = (data || {}).capability_writes || {};
    return CAP_WRITE_COUNTERS.some(function (c) { return num0(writes[c[0]]) > 0; });
  }

  function doctorWriteFailures(rec) {
    var writes = rec.data.capability_writes;
    var row = document.createElement('div');
    row.className = 'doccounts';
    CAP_WRITE_COUNTERS.forEach(function (c) {
      row.appendChild(doctorCount(c[1], num0(writes[c[0]]), 'bad'));
    });
    return card(CAP_WRITES_TITLE, 'A learned verdict may not survive a restart', row);
  }

  function docText(cls, value) {
    var span = document.createElement('span');
    span.className = cls;
    span.textContent = (value === null || value === undefined || value === '')
      ? '-' : String(value);
    return span;
  }
  // ---- end tab:doctor --------------------------------------------------
