  // ---- the report of one problem ----------------------------------------

  // The browser tests drive the report (page_browser_problems_tests.rs); the
  // look of it is verified BY HAND -- see dashboard-manual-checklist.md beside
  // this source, and run it before shipping a change here.
  //
  // Opening the link sends its text to GitHub at once, so the reader must have
  // seen all of it. One object, the value of each form field by the field's
  // id (reportFields), is the source of both the shown text and the link;
  // neither is ever read back from the other. The object is made from facts
  // taken when the report opens, so a refresh cannot change what was read.
  var REPORT_FORM_URL = 'https://github.com/meepolabs/routectl/issues/new';
  var REPORT_FORM = 'bug_report.yml';
  var REPORT_LINK_MAX = 6000;

  // The form's fields the report fills and the ones it never does, each with
  // the form's own label.
  var REPORT_FIELDS = [
    ['version', 'routectl version'],
    ['harness', 'Harness and its version'],
    ['system', 'Operating system and architecture'],
    ['error', 'Exact error text'],
    ['steps', 'Steps to reproduce'],
    ['actual', 'What happened instead']
  ];
  var REPORT_FIELDS_LEFT = [
    ['setup', 'Setup'],
    ['expected', 'What you expected'],
    ['doctor', 'routectl doctor output'],
    ['reviewed', 'Before you submit']
  ];
  // What to do for a field left to the user, where its label alone does not say.
  var REPORT_LEFT_WORDS = {
    doctor: 'The output of `routectl doctor`',
    reviewed: 'The checkbox under Before you submit'
  };
  var REPORT_LINE_FIELDS = ['version', 'harness', 'system'];

  var HARNESS_NAMES = { claude_code: 'Claude Code', codex_cli: 'Codex' };

  // The open report's facts, and the id of the button that opened it.
  var reportFacts = null;
  var reportOpener = null;

  // ---- report: its text --------------------------------------------------

  // `text` as a Markdown code block that no line of it can end: a block ends
  // only at a line of at least as many backticks as opened it, and the
  // opening line has one more than the longest run anywhere in `text`.
  function fencedBlock(text) {
    var runs = String(text).match(new RegExp('`+', 'g')) || [];
    var longest = runs.reduce(function (n, run) { return Math.max(n, run.length); }, 2);
    var fence = '`'.repeat(longest + 1);
    var end = String(text).slice(-1) === '\n' ? '' : '\n';
    return fence + 'text\n' + text + end + fence;
  }

  // A word for a field that stands outside a block of the report's own. Every
  // word the server sends there is made of these characters.
  function plainWord(value) {
    return String(value).replace(/[^A-Za-z0-9_.\/-]/g, '?');
  }

  function utcText(ms) {
    if (!isClockInstant(ms)) { return UNKNOWN_TIME_TEXT; }
    return new Date(ms).toISOString().slice(0, 16).replace('T', ' ') + ' UTC';
  }

  function harnessText(row) {
    var name = ownWords(HARNESS_NAMES, row.harness);
    if (!name) { return null; }
    return name + (row.harness_version ? ' ' + plainWord(row.harness_version) : ', version unknown');
  }

  function actualText(row, isLimit) {
    var words = problemWords(row, isLimit);
    var facts = [
      'kind: ' + row.kind,
      'provider format: ' + problemProvider(row).toLowerCase(),
      'client format: ' + row.client_format,
      'reply: ' + (row.streamed ? 'streamed' : 'whole'),
      'model: ' + (row.model || problemModel(row).toLowerCase()),
      'count: ' + row.count + ' since routectl started',
      'first seen: ' + utcText(row.first_seen_ms),
      'last seen: ' + utcText(row.last_seen_ms)
    ];
    if (row.paths.length) { facts.push('places:'); }
    row.paths.forEach(function (path) { facts.push('  ' + path); });
    return (words || 'routectl listed a kind its dashboard has no words for') + '.\n\n' +
      fencedBlock(facts.join('\n'));
  }

  function stepsText(row) {
    if (!row.outline) { return null; }
    var lead = 'Send a request of this form through routectl. This is an outline of a request ' +
      'that showed the problem.';
    if (row.no_outline) {
      lead += ' It is of an earlier request, ' + utcText(row.outline.seen_ms) +
        '; the last one ' + noOutlineWords(row.no_outline) + '.';
    }
    return lead + '\n\n' + fencedBlock(row.outline.text);
  }

  // Everything the report can say, as text, taken once from the row.
  function factsOf(row, isLimit, data) {
    return {
      subject: problemWords(row, isLimit) || String(row.kind),
      version: 'routectl ' + plainWord(data.version),
      harness: harnessText(row),
      system: plainWord(data.os) + ', ' + plainWord(data.arch),
      error: plainWord(row.kind),
      steps: stepsText(row),
      actual: actualText(row, isLimit),
      missing: row.outline ? null
        : 'There are no reproduction details: the request ' + noOutlineWords(row.no_outline) + '.'
    };
  }

  // The report: the text of each field it fills, by the field's id. `steps`
  // is what stands under "Steps to reproduce", or null to leave it out.
  function reportFields(facts, steps) {
    var fields = {};
    REPORT_FIELDS.forEach(function (pair) {
      var value = pair[0] === 'steps' ? steps : facts[pair[0]];
      if (value) { fields[pair[0]] = value; }
    });
    return fields;
  }

  function reportLink(fields) {
    var link = new URL(REPORT_FORM_URL);
    link.searchParams.append('template', REPORT_FORM);
    REPORT_FIELDS.forEach(function (pair) {
      if (fields[pair[0]]) { link.searchParams.append(pair[0], fields[pair[0]]); }
    });
    return link.href;
  }

  // What stands in for an outline that does not fit: it is left out whole,
  // never cut, since half an outline describes another request.
  var STEPS_TOO_LONG = 'The reproduction details were too long for the link. Paste them here.';
  var STEPS_LEFT_WORDS = 'Steps to reproduce: paste the copied details';

  // The report under the option as it stands: its fields, its link, and the
  // steps to copy when they do not fit into the link.
  function currentReport() {
    var steps = el('report-outline').checked ? reportFacts.steps : null;
    var fields = reportFields(reportFacts, steps);
    var link = reportLink(fields);
    if (!steps || link.length <= REPORT_LINK_MAX) { return { fields: fields, link: link, copy: null }; }
    fields = reportFields(reportFacts, STEPS_TOO_LONG);
    return { fields: fields, link: reportLink(fields), copy: steps };
  }

  // ---- report: drawing it ------------------------------------------------

  function drawReport() {
    var report = currentReport();
    swapNode('report-fields', reportFieldList(report.fields));
    swapNode('report-left', reportLeftList(report));
    el('report-go').href = report.link;
    el('report-long').hidden = !report.copy;
    el('report-copied').textContent = '';
    var copy = document.createElement('div');
    if (report.copy) {
      var label = document.createElement('p');
      label.className = 'report-hint';
      label.textContent = 'Reproduction details to copy';
      copy.append(label, copyableCode('report-copy-code', report.copy));
    }
    swapNode('report-copy-text', copy);
  }

  // Put `fresh` in the place of the element `id`, under that id.
  function swapNode(id, fresh) {
    var old = el(id);
    fresh.id = id;
    old.parentNode.replaceChild(fresh, old);
  }

  function reportFieldList(fields) {
    var list = document.createElement('dl');
    list.className = 'report-fields';
    REPORT_FIELDS.forEach(function (pair) {
      if (!fields[pair[0]]) { return; }
      var isLine = REPORT_LINE_FIELDS.indexOf(pair[0]) >= 0;
      var field = document.createElement('div');
      field.className = 'report-field' + (isLine ? ' report-field--line' : '');
      var label = document.createElement('dt');
      label.textContent = pair[1];
      var value = document.createElement('dd');
      value.className = isLine ? 'report-line' : 'report-text';
      value.setAttribute('data-field', pair[0]);
      value.textContent = fields[pair[0]];
      field.appendChild(label);
      field.appendChild(value);
      list.appendChild(field);
    });
    return list;
  }

  // What the report leaves to the user: the details to paste first, when they
  // did not fit, then each field of the form it does not fill.
  function reportLeftList(report) {
    var left = document.createElement('div');
    left.className = 'report-left';
    var lead = document.createElement('p');
    lead.textContent = 'Still to fill in on GitHub:';
    var list = document.createElement('ul');
    var unfilled = REPORT_FIELDS.filter(function (pair) { return !report.fields[pair[0]]; })
      .concat(REPORT_FIELDS_LEFT)
      .map(function (pair) { return ownWords(REPORT_LEFT_WORDS, pair[0]) || pair[1]; });
    (report.copy ? [STEPS_LEFT_WORDS] : []).concat(unfilled).forEach(function (words) {
      var item = document.createElement('li');
      item.appendChild(remediationText(words));
      list.appendChild(item);
    });
    left.appendChild(lead);
    left.appendChild(list);
    return left;
  }

  // ---- report: opening, closing, copying ---------------------------------

  // The `report-problem` action of the row with id `rowId`.
  function onReportProblem(rowId, node) {
    var data = SOURCES[PROBLEMS_SOURCE].data;
    if (!data) { return; }
    var isRow = function (row) { return row.id === rowId; };
    var limit = data.known_limits.filter(isRow)[0];
    var row = data.problems.filter(isRow)[0] || limit;
    if (!row) { return; }
    reportFacts = factsOf(row, row === limit, data);
    reportOpener = node.id;
    el('report-outline').checked = reportFacts.steps !== null;
    el('report-option').hidden = reportFacts.steps === null;
    el('report-subject').textContent = reportFacts.subject;
    showLiveText(el('report-no-outline'), reportFacts.missing || '');
    drawReport();
    el('report').showModal();
    el('report-body').scrollTop = 0;
    el('report-title').focus();
  }

  // Focus goes back to the button that opened the report, which a refresh may
  // have taken away with its row; then to the open view's tab.
  function leaveReport() {
    if (el('report').open || reportOpener === null) { return; }
    (el(reportOpener) || el('tab-' + activeTab)).focus();
    reportOpener = null;
  }

  function closeReport() {
    el('report').close();
    leaveReport();
  }

  var COPIED_TEXT = 'Copied.';
  var COPY_BY_HAND_TEXT = 'The text is selected: press Ctrl+C, or Cmd+C on a Mac, to copy it.';

  // A copy can settle after its window was closed or shows another text.
  // Every text drawn is a new node, so the copied one still being on the page,
  // in an open window, says that the answer belongs to what is shown.
  function copyReportSteps() {
    var code = el('report-copy-text').querySelector('.report-copy-code');
    if (!code) { return; }
    var isShown = function () { return el('report').open && code.isConnected; };
    var say = function (text) { if (isShown()) { el('report-copied').textContent = text; } };
    var bySelection = function () {
      if (!isShown()) { return; }
      selectNodeText(code);
      say(document.execCommand('copy') ? COPIED_TEXT : COPY_BY_HAND_TEXT);
    };
    var board = navigator.clipboard;
    if (!board || typeof board.writeText !== 'function') { bySelection(); return; }
    board.writeText(code.textContent).then(function () { say(COPIED_TEXT); }, bySelection);
  }

  function initReport() {
    var dialog = el('report');
    dialog.addEventListener('close', leaveReport);
    dialog.addEventListener('keydown', function (e) { selectFocusedCode(dialog, e); });
    el('report-close').addEventListener('click', closeReport);
    el('report-outline').addEventListener('change', drawReport);
    el('report-copy').addEventListener('click', copyReportSteps);
  }
  // ---- end the report of one problem ------------------------------------
