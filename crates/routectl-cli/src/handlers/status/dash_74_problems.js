  // ---- doctor: problems and known limits --------------------------------

  // What routectl itself got wrong since it started, and below it, closed,
  // what a provider's format has no place for. Both come from the problems
  // source, which is read on its own (problemsRound). A row's Report button
  // opens the report (dash_85_report.js).
  var PROBLEMS_TITLE = 'Problems since routectl started';
  var PROBLEMS_TITLE_ID = 'doctor-problems-title';
  var PROBLEMS_SCOPE = 'Errors of routectl\'s own. Provider outages, rate limits and refused logins ' +
    'are not listed here.';

  var PROBLEM_WORDS = {
    internal_error: 'routectl failed with an error of its own',
    reply_unreadable: 'routectl could not read the provider\'s reply',
    reply_not_rendered: 'routectl could not write the reply in the client\'s format'
  };

  // The kinds `unexplained_change/<request or response>/<class>`, by what
  // follows the prefix.
  var CHANGE_PREFIX = 'unexplained_change/';
  var CHANGE_WORDS = {
    'request/missing': 'Part of the request went missing, and routectl does not know why',
    'request/moved': 'Part of the request moved, and routectl does not know why',
    'request/changed': 'Part of the request changed, and routectl does not know why',
    'request/added': 'Something was added to the request, and routectl does not know why',
    'request/translation_unconsumed': 'Part of the request was not translated, and routectl did not record it',
    'response/missing': 'Part of the reply went missing, and routectl does not know why',
    'response/moved': 'Part of the reply moved, and routectl does not know why',
    'response/changed': 'Part of the reply changed, and routectl does not know why',
    'response/added': 'Something was added to the reply, and routectl does not know why',
    'response/translation_unconsumed': 'Part of the reply was not translated, and routectl did not record it'
  };

  // The class part of a known limit's kind, `<lane>/<class>`, in words that
  // hold for every lane.
  var LOSS_WORDS = {
    anthropic_beta_rejected_by_bedrock: 'A beta feature the provider refuses was left out',
    anthropic_beta_unsupported: 'Beta features the client asked for were left out',
    anthropic_format_unrepresentable: 'Settings only Claude models understand were left out',
    builtin_tool_unrepresentable: 'A built-in tool was left out',
    cache_control_members_dropped: 'Some options of a prompt cache marker were left out',
    cache_control_unsupported: 'Prompt cache markers were left out',
    citation_unrepresentable: 'A citation was left out',
    codex_empty_optional_dropped: 'Empty optional arguments of a tool call were left out',
    content_part_unrepresentable: 'A part of a message was left out',
    context_management_thinking_withheld: 'Thinking was left out because the history held none',
    document_block_unrepresentable: 'A document was left out',
    document_citations_unsupported: 'The request to cite a document was left out',
    document_content_block_unsupported: 'A part of a document that is not text was left out',
    document_media_type_unsupported: 'A document of a type the provider does not take was left out',
    document_source_no_inline_bytes: 'A document sent without its data was left out',
    document_source_unrepresentable: 'A document was left out because of how it was attached',
    file_no_inline_bytes: 'A file sent without its data was left out',
    file_part_unrepresentable: 'A file was left out',
    forcing_tool_choice_without_tools: 'A forced tool choice was left out because no tool was sent',
    foreign_dialect_extra: 'Settings only the client\'s format has were left out',
    foreign_reasoning_unreplayable: 'Earlier reasoning from another provider was left out',
    foreign_search_result: 'Earlier search results from another provider were left out',
    freeform_tool_unrepresentable: 'A tool that takes free text was left out',
    history_reasoning_stripped: 'Earlier reasoning was left out',
    history_reasoning_value_conflict: 'One of two versions of earlier reasoning was left out',
    hosted_web_search_unrepresentable: 'Web search was left out',
    image_media_type_unsupported: 'An image of a type the provider does not take was left out',
    image_source_kind_unrepresentable: 'An image was left out because of how it was attached',
    image_source_no_inline_bytes: 'An image sent without its data was left out',
    image_source_unrepresentable: 'An image was left out because of how it was attached',
    image_url_data_uri_unparseable: 'An image whose data could not be read was left out',
    image_url_unrepresentable: 'An image given by its address was left out',
    late_content_never_opened: 'Content that came only at the end of a stream was left out',
    namespace_tool_name_collision: 'A tool was left out because another has the same name',
    non_custom_tool_unrepresentable: 'A built-in tool was left out',
    one_tool_call_not_carried: 'The limit to one tool call at a time was left out',
    output_item_unrepresentable: 'A part of the reply was left out',
    prompt_cache_field_withheld: 'Prompt cache settings were left out',
    reasoning_controls_unrepresentable: 'A reasoning setting was left out',
    reasoning_detail_kind_unsupported: 'Earlier reasoning of an unknown kind was left out',
    reasoning_effort_unrecognized: 'A reasoning effort the provider does not have was left out',
    reasoning_foreign_format_unsupported: 'Earlier reasoning in another format was left out',
    reasoning_format_foreign: 'Earlier reasoning in another format was left out',
    reasoning_plaintext_unsupported: 'Earlier reasoning in plain text was left out',
    reasoning_scheme_incompatible: 'Earlier reasoning the provider cannot read was left out',
    reasoning_signature_missing: 'Earlier reasoning without a signature was left out',
    reasoning_summary_unsupported: 'A summary of earlier reasoning was left out',
    reasoning_text_unsigned: 'Earlier reasoning text without a signature was left out',
    redacted_thinking_unsupported: 'Earlier hidden thinking was left out',
    response_format_keys_unrepresentable: 'Some options of the output format were left out',
    response_format_schema_missing: 'An output format without a schema was left out',
    response_format_shape_unrepresentable: 'The output format was left out',
    response_format_type_unrepresentable: 'The output format was left out',
    response_format_unrepresentable: 'The output format was left out',
    sampling_param_unsupported: 'A sampling setting such as temperature was left out',
    schema_keyword_unsupported: 'A rule in a schema was left out',
    search_setting_unsupported: 'A web search setting was left out',
    system_part_unrepresentable: 'A part of the system prompt that is not text was left out',
    text_delta_without_open_item: 'Streamed text that belonged to no message was left out',
    thinking_after_search_unsupported: 'Earlier thinking after a web search was left out',
    thinking_type_unrepresentable: 'A thinking setting was left out',
    tool_call_no_function_object: 'An earlier tool call without a function was left out',
    tool_choice_name_missing: 'A tool choice that names no tool was left out',
    tool_choice_shape_unrepresentable: 'A tool choice the format cannot express was left out',
    tool_def_unnamed: 'A tool without a name was left out',
    tool_result_document_unrepresentable: 'A document in a tool result was left out',
    tool_result_image_source_unrepresentable: 'An image in a tool result was left out',
    tool_result_media_unrepresentable: 'An image or a file in a tool result was left out',
    tool_result_part_unsupported: 'A part of a tool result was left out',
    tool_result_unknown_block_unrepresentable: 'An unknown part of a tool result was left out',
    unknown_content_block_unrepresentable: 'An unknown part of a message was left out',
    unknown_member_withheld: 'A field routectl does not know was left out'
  };

  // Why the last request of a row has no outline, as the end of a sentence.
  var NO_OUTLINE_WORDS = {
    body_too_large: 'was larger than 2 MiB',
    not_outlined: 'could not be described'
  };

  function ownWords(table, key) {
    return Object.prototype.hasOwnProperty.call(table, key) ? table[key] : null;
  }

  // The words for a row's kind, or null for a kind this build does not know,
  // which every caller then shows as its token.
  function problemWords(row, isLimit) {
    var kind = String(row.kind);
    if (isLimit) { return ownWords(LOSS_WORDS, kind.slice(kind.lastIndexOf(HASH_SEP) + 1)); }
    if (kind.indexOf(CHANGE_PREFIX) === 0) {
      return ownWords(CHANGE_WORDS, kind.slice(CHANGE_PREFIX.length));
    }
    return ownWords(PROBLEM_WORDS, kind);
  }

  // Goes into the report outside its code blocks, so a word this build does
  // not know is written as a plain one.
  function noOutlineWords(token) {
    return ownWords(NO_OUTLINE_WORDS, token) || 'has none (' + plainWord(token) + ')';
  }

  // No model is named for a request that was handed to targets of several
  // models or to none. A target that was only skipped does not count.
  function problemModel(row) {
    if (row.model) { return String(row.model); }
    return row.fell_back ? 'Several were tried' : 'None was reached';
  }

  function problemProvider(row) {
    return row.provider_format ? String(row.provider_format) : 'None was called';
  }

  function hasProblemLists(data) {
    return isPlainObject(data) && Array.isArray(data.problems) && Array.isArray(data.known_limits);
  }

  // Whether the source holds a list with a row in it. In every other state the
  // list's own section says all there is to say.
  function listsProblems() {
    var rec = SOURCES[PROBLEMS_SOURCE];
    return !stateCard(rec) && hasProblemLists(rec.data) && rec.data.problems.length > 0;
  }

  // How many entries the list further down holds, and the way there. An entry
  // can stand for many errors, so the words name what is counted, and since
  // when: none of it need be wrong now. The link's address is the view's own:
  // one of the list alone would be read as another view.
  var OWN_ERRORS_TITLE = 'routectl\'s own errors';

  function problemsPointer(rec) {
    var count = rec.data.problems.length;
    var link = viewLink(viewFor('doctor'));
    link.textContent = 'See the list';
    setAction(link, 'see-problems');
    return doctorCountRow('errors', OWN_ERRORS_TITLE, 'docproblems',
      humanCount(count) + phrase(count, ' entry', ' entries') + ' since start', link);
  }

  function onSeeProblems() {
    var title = el(PROBLEMS_TITLE_ID);
    if (!title) { return; }
    title.closest('.card').scrollIntoView({ block: 'start' });
    title.focus({ preventScroll: true });
  }

  function problemsSection(rec) {
    var data = rec.data;
    var nowMs = panelNowMs(rec);
    if (!hasProblemLists(data)) {
      throw new Error('problems payload carries no lists');
    }
    var body = document.createElement('div');
    body.className = 'problems-body';
    body.appendChild(problemsText('problems-lead problems-scope', PROBLEMS_SCOPE));
    if (rec.state === 'stale') {
      body.appendChild(problemsText('problems-note problems-stale', 'Last read at ' +
        clockText(rec.liveAt.getTime(), Date.now()) + '. The list is not answering; retrying.'));
    }
    if (data.problems.length) {
      body.appendChild(problemsTable(mkTable('doctor-problems', PROBLEMS_TITLE, problemColumns(),
        { rowKey: problemKey }), data.problems, false, nowMs));
    } else {
      body.appendChild(problemsText('problems-note', 'routectl has seen no errors of its own.'));
    }
    problemNotes(data).forEach(function (text) { body.appendChild(problemsText('problems-note', text)); });
    body.appendChild(knownLimits(data.known_limits, nowMs));
    var shell = card(PROBLEMS_TITLE, 'Started ' + clockText(data.started_ms, nowMs), body);
    shell.classList.add('problems-card');
    var title = shell.querySelector('.card-title');
    title.id = PROBLEMS_TITLE_ID;
    title.tabIndex = -1;
    return shell;
  }

  function problemsText(cls, text) {
    var p = document.createElement('p');
    p.className = cls;
    p.textContent = text;
    return p;
  }

  // What the list cannot show, each said only when there is any.
  function problemNotes(data) {
    var notes = [];
    if (data.problems.some(function (row) { return String(row.kind).indexOf(CHANGE_PREFIX) === 0; })) {
      notes.push('routectl looks for changes it cannot explain in a sample of the requests, so ' +
        'their counts are lower than what happened.');
    }
    if (data.problems.some(function (row) { return row.kind === 'reply_unreadable'; })) {
      notes.push('A reply routectl could not read is counted each time, also when another model ' +
        'then answered the request.');
    }
    var dropped = num0(data.kinds_dropped);
    if (dropped > 0) {
      notes.push(humanCount(dropped) + phrase(dropped, ' older entry was', ' older entries were') +
        ' removed to make room.');
    }
    var failed = num0(data.outline_failures);
    if (failed > 0) {
      notes.push('For ' + humanCount(failed) + phrase(failed, ' request', ' requests') +
        ', no reproduction details could be made.');
    }
    return notes;
  }

  function knownLimits(rows, nowMs) {
    var inside = document.createElement('div');
    inside.className = 'problems-limits';
    inside.appendChild(problemsText('problems-lead', rows.length
      ? 'What a provider\'s format has no place for, so routectl leaves it out. ' +
        'Report one that is wrong or out of date.'
      : 'None seen.'));
    if (rows.length) {
      inside.appendChild(problemsTable(mkTable('doctor-known-limits', 'Known limits', problemColumns(),
        { rowKey: problemKey }), rows, true, nowMs));
    }
    var det = buildExpander('doctor-limits', 'Known limits', inside);
    var sum = det.querySelector('summary');
    sum.appendChild(document.createTextNode(' '));
    sum.appendChild(docText('docpass-count', String(rows.length)));
    return det;
  }

  function problemKey(row) { return row.id; }

  function problemColumns() {
    return [W('What happened'), N('Count'), C('Last seen'), C('First seen'), C('Model'),
      C('Client format'), C('Provider format'), C('Reply'), C('Report')];
  }

  function problemsTable(tbl, rows, isLimit, nowMs) {
    tbl.t.classList.add('problems-table');
    fillRows(tbl, rows, function (row, key) {
      var rid = rowDomId(tbl.id, key);
      trow(tbl, [
        problemCell(row, isLimit, nowMs),
        humanCount(row.count),
        clockText(row.last_seen_ms, nowMs),
        clockText(row.first_seen_ms, nowMs),
        problemModel(row),
        row.client_format,
        problemProvider(row),
        row.streamed ? 'Streamed' : 'Whole',
        reportButton(row, isLimit, rid)
      ]);
      tbl.tb.lastChild.id = rid;
    });
    return tableScroll(tbl);
  }

  // The words, then on lines of their own the exact kind of a known limit,
  // which is what a maintainer searches for, and what is odd about the row's
  // outline.
  function problemCell(row, isLimit, nowMs) {
    var cell = document.createDocumentFragment();
    var words = problemWords(row, isLimit);
    cell.appendChild(problemLine('problem-words', words || row.kind));
    if (isLimit && words) { cell.appendChild(problemKindLine(row.kind)); }
    if (row.no_outline) { cell.appendChild(problemLine('problem-note', outlineNote(row, nowMs))); }
    return cell;
  }

  function problemLine(cls, text) {
    var line = document.createElement('div');
    line.className = cls;
    line.textContent = String(text);
    return line;
  }

  // The kind with a break offered after each separator, so it never splits
  // inside a word; a <wbr> adds nothing to the text a copy takes.
  function problemKindLine(kind) {
    var line = problemLine('problem-kind', '');
    String(kind).split(new RegExp('([_' + HASH_SEP + '])')).forEach(function (part, i) {
      if (part) { line.appendChild(document.createTextNode(part)); }
      if (i % 2) { line.appendChild(document.createElement('wbr')); }
    });
    return line;
  }

  function outlineNote(row, nowMs) {
    var why = noOutlineWords(row.no_outline);
    if (!row.outline) { return 'No reproduction details: the request ' + why + '.'; }
    return 'Reproduction details are from an earlier request, ' +
      clockText(row.outline.seen_ms, nowMs) + '; the last one ' + why + '.';
  }

  function reportButton(row, isLimit, rid) {
    var btn = document.createElement('button');
    btn.type = 'button';
    btn.id = rid + '-report';
    btn.className = 'report-btn problem-report';
    btn.textContent = 'Report';
    btn.appendChild(srOnlyText(': ' + (problemWords(row, isLimit) || row.kind)));
    btn.setAttribute('aria-haspopup', 'dialog');
    setAction(btn, 'report-problem', row.id);
    return btn;
  }
  // ---- end doctor: problems and known limits ----------------------------
