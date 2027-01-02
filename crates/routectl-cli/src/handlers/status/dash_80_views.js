  // ---- views -----------------------------------------------------------

  // The one view registry. Array order is tab order, and `id` names the
  // view's markup: `tab-<id>`, `badge-<id>`, `pane-<id>`, `status-<id>` and
  // `body-<id>` in dashboard.html, in this order (page.rs checks both).
  //
  //   sources  every source the view reads. The poll loop re-renders a view
  //            only when one of ITS sources lands, so a dead QUERY degrades
  //            the query-backed views and leaves the GET-backed ones alone.
  //            The FIRST entry is the view's primary source: it drives the
  //            freshness line (a QUERY's own section says it instead), the
  //            tab badge (unless `badge` names another
  //            source) and the whole-view state card, so a multi-source view
  //            names the source that owns its subject first (Traffic leads
  //            with the QUERY its usage cards read; the routing sections
  //            under them guard their own sources). The
  //            FIRST QUERY source listed, primary or not, is the one request
  //            the view issues (viewQuerySource); a view lists at most one.
  //   badge    optional: the source whose problem count the tab badge
  //            shows, when that is not the primary. It need not be one of
  //            `sources`.
  //   span     null for a windowed view. Otherwise what the view's figures
  //            span instead of a window: the picker dims and goes inert on
  //            it rather than promising a filter that does not reach the
  //            figures, and the span is shown beside it.
  //   build    build(primaryRec) -> Node, per the contract in dash_50_dom.js;
  //            every section it composes goes through viewSection, which
  //            hands that section's builder its own source's record.
  var VIEWS = [
    {
      id: 'now',
      label: 'Now',
      sources: ['attention', 'accounts', QUERY_SERIES_SOURCE, 'config'],
      span: null,
      build: buildNow
    },
    {
      id: 'accounts',
      label: 'Accounts',
      sources: ['accounts', 'health', QUERY_SEATS_SOURCE],
      span: null,
      build: buildAccounts
    },
    {
      id: 'traffic',
      label: 'Traffic',
      sources: [QUERY_SOURCE, 'config'],
      span: null,
      build: buildTraffic
    },
    {
      id: 'models',
      label: 'Models',
      sources: ['models', 'attention', QUERY_MODELS_SOURCE],
      span: 'current state',
      build: buildModels
    },
    {
      id: 'config',
      label: 'Config',
      sources: ['config'],
      span: 'current state',
      build: buildConfigView
    },
    {
      id: 'doctor',
      label: 'Doctor',
      sources: ['attention', 'doctor', 'models', PROBLEMS_SOURCE],
      badge: 'attention',
      span: 'current state',
      build: buildDoctorView
    }
  ];

  // Tab tokens from before the six views, kept so a saved or shared link
  // still opens the view that took over its content.
  var LEGACY_VIEW_IDS = {
    overview: 'now',
    usage: 'traffic',
    routing: 'traffic',
    health: 'accounts'
  };

  // Each view composes its sections through viewSection (dash_40_render.js),
  // naming the source each section reads: the host, not the section, owns
  // that section's panel states, its fault boundary and its stale and
  // pending marks. Controls over the page selection sit beside the sections,
  // so a section showing a state card never takes them with it.

  // What needs attention, from the daemon's list, then where traffic is
  // going: the windowed QUERY's provider cards and tiles, then how each
  // subscription account is doing. The scope reset line stands in for the
  // provider cards when a scoped query has nothing renderable.
  function buildNow() {
    var stack = tabStack();
    stack.appendChild(viewSection('attention', nowAttentionSection, 'Needs attention'));
    if (hasQueryScope() && stateCard(SOURCES[QUERY_SERIES_SOURCE])) {
      stack.appendChild(scopeRecovery());
    }
    stack.appendChild(viewSection(QUERY_SERIES_SOURCE, buildOverview, PROVIDERS_TITLE));
    stack.appendChild(viewSection('accounts', accountsGlanceSection, 'Accounts'));
    return stack;
  }

  // Every configured credential by pool, from the accounts panel, with the
  // pool headers' usable counts read from health and each row's traffic in
  // the selected range read from the seat QUERY inside it; then the two
  // background drivers that keep the logins and readings fresh. The range
  // moves the traffic lines only: logins and windows are current state. An
  // inherited provider scope narrows that QUERY, so it is shown and can be
  // lifted here.
  function buildAccounts() {
    var stack = tabStack();
    if (hasQueryScope()) {
      stack.appendChild(scopeStrip('accounts', 'The traffic lines count this provider only'));
    }
    stack.appendChild(viewSection('accounts', accountsPoolSection, 'Accounts by pool'));
    stack.appendChild(viewSection('accounts', accountsDriverSection, 'Background jobs'));
    return stack;
  }

  function buildConfigView() {
    return viewSection('config', buildConfig, CONFIG_SOURCE_TITLE);
  }

  // What needs attention, from the daemon's list (the same items Now shows),
  // what the doctor report found, then one card with a fact per row: the
  // report's own, how many model problems the Models view lists and how many
  // errors of routectl's own the list at the end holds. Each of those rows
  // reads its own source, so a failed read costs its row and not the card.
  function buildDoctorView() {
    var stack = tabStack();
    stack.appendChild(viewSection('attention', doctorAttentionSection, 'Needs attention'));
    if (hasDoctorFindings()) {
      stack.appendChild(viewSection('doctor', doctorFindingsSection, FINDINGS_TITLE));
    }
    var rows = [
      viewSection('doctor', doctorReportRows),
      viewSection('models', doctorModelProblemsSection, MODEL_PROBLEMS_TITLE)
    ];
    if (listsProblems()) {
      rows.push(viewSection(PROBLEMS_SOURCE, problemsPointer, OWN_ERRORS_TITLE));
    }
    stack.appendChild(doctorReportCard(rows));
    if (hasWriteFailures(readableDoctor())) {
      stack.appendChild(viewSection('doctor', doctorWriteFailures, CAP_WRITES_TITLE));
    }
    stack.appendChild(viewSection(PROBLEMS_SOURCE, problemsSection, PROBLEMS_TITLE,
      'The problem list did not answer'));
    return stack;
  }

  // The registered view with this id, or null.
  function viewFor(id) {
    for (var i = 0; i < VIEWS.length; i++) {
      if (VIEWS[i].id === id) { return VIEWS[i]; }
    }
    return null;
  }

  // The view a hash token names: a registered id as is, an old tab token as
  // its successor, anything else as the first view.
  function canonicalViewId(token) {
    if (Object.prototype.hasOwnProperty.call(LEGACY_VIEW_IDS, token)) {
      return LEGACY_VIEW_IDS[token];
    }
    return viewFor(token) ? token : VIEWS[0].id;
  }

  // The QUERY source a view issues its request for, or null when the view
  // reads no QUERY: the first QUERY read in its sources, which need not be
  // its primary (a GET-led view can still carry a ranged roll-up).
  function viewQuerySource(view) {
    for (var i = 0; i < view.sources.length; i++) {
      if (QUERY_SOURCES.indexOf(view.sources[i]) >= 0) { return view.sources[i]; }
    }
    return null;
  }

  // A span as the word beside the dimmed picker. Without it the picker reads
  // as broken rather than as not applicable.
  function spanLabel(span) {
    return span.charAt(0).toUpperCase() + span.slice(1);
  }
  // ---- end views -------------------------------------------------------
