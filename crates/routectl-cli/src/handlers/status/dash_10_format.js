  // ---- number + time humanizers (match the CLI's usage formatters) -----

  // Compact a count exactly as the CLI's `human_count`: below 10000 the
  // plain integer; else one decimal with a K/M/B suffix, trimming ".0".
  // Null/undefined/non-finite render as "-".
  function humanCount(n) {
    if (n === null || n === undefined) { return '-'; }
    var x = Number(n);
    if (!isFinite(x)) { return '-'; }
    var neg = x < 0, a = Math.abs(x);
    if (a < 10000) { return (neg ? '-' : '') + String(Math.trunc(a)); }
    var v, s;
    if (a >= 1e9) { v = a / 1e9; s = 'B'; }
    else if (a >= 1e6) { v = a / 1e6; s = 'M'; }
    else { v = a / 1e3; s = 'K'; }
    var body = v.toFixed(1);
    if (body.slice(-2) === '.0') { body = body.slice(0, -2); }
    return (neg ? '-' : '') + body + s;
  }

  function num0(x) { var n = Number(x); return isFinite(n) ? n : 0; }

  // A whole number with a comma between each group of three digits, as the
  // CLI's capability grid writes a token count (`8,192`).
  function groupedDigits(n) {
    var digits = String(Math.trunc(Math.abs(n)));
    var out = '';
    for (var i = 0; i < digits.length; i++) {
      if (i > 0 && (digits.length - i) % 3 === 0) { out += ','; }
      out += digits.charAt(i);
    }
    return (n < 0 ? '-' : '') + out;
  }

  function phrase(n, one, many) { return n === 1 ? one : many; }

  // A seat is named "provider_entry (login_label)", or by its entry alone
  // when the login carries no label.
  function seatName(entry, label) {
    var name = String(entry);
    return label ? name + ' (' + String(label) + ')' : name;
  }

  // A percentage that ARRIVED as a percentage (the ledger's own weighted
  // cache-hit share), to whole precision. A non-positive share renders "0%"
  // faintly at its call site rather than as an absence: zero warm reads is a
  // measurement, not a missing one.
  function pctText(v) {
    var x = Number(v);
    return (isFinite(x) ? Math.round(x) : 0) + '%';
  }

  // A cache-hit percentage, the same rule as the CLI's `cache_hit_text`:
  // exactly 100 reads "100%"; above 99 keeps one decimal rounded DOWN, so a
  // rate short of 100 never reads as 100 ("99.96" -> "99.9%"); anything else
  // is a whole percent; null or non-finite is "-".
  function cacheHitText(pct) {
    if (pct === null || pct === undefined) { return '-'; }
    var x = Number(pct);
    if (!isFinite(x)) { return '-'; }
    if (x > 99 && x < 100) {
      var tenths = Math.floor(x * 10);
      return Math.floor(tenths / 10) + '.' + (tenths % 10) + '%';
    }
    return Math.round(x) + '%';
  }

  // Relative age of an as_of instant in seconds -> humane phrase. Seconds stay
  // exact below a minute: on a 5s cadence the figures are only ever a handful of
  // seconds old, and coarsening that range to a word would make the one label
  // that reports freshness look frozen.
  function relAge(sec) {
    return humanDuration(sec * 1000) + ' ago';
  }

  // Percentage from a 0..1 fraction (quota utilization), rounded to whole.
  function pctFrac(f) {
    if (f === null || f === undefined) { return '-'; }
    var x = Number(f);
    return isFinite(x) ? Math.round(x * 100) + '%' : '-';
  }

  // Humane duration for a millisecond span (circuit "open for"). Coarse by
  // design: whole seconds under a minute, whole minutes under an hour, else
  // whole hours. Negative spans are clamped by the caller.
  function humanDuration(ms) {
    var sec = Math.floor(ms / 1000);
    if (sec < 60) { return sec + ' s'; }
    if (sec < 3600) { return Math.floor(sec / 60) + ' min'; }
    return Math.floor(sec / 3600) + ' h';
  }

  // How long a state has held, in the words the daemon's attention items
  // use for the same span (`for 6 min`), so a lane and the cause line over
  // it never read one instant two ways: under a minute, whole minutes, whole
  // hours, then days, each rounded down. Negative spans are clamped by the
  // caller.
  var SPAN_MINUTE_MS = 60000;
  var SPAN_HOUR_MS = 60 * SPAN_MINUTE_MS;
  var SPAN_DAY_MS = 24 * SPAN_HOUR_MS;

  function spanText(ms) {
    if (ms < SPAN_MINUTE_MS) { return 'under 1 min'; }
    if (ms < SPAN_HOUR_MS) { return Math.floor(ms / SPAN_MINUTE_MS) + ' min'; }
    if (ms < SPAN_DAY_MS) { return Math.floor(ms / SPAN_HOUR_MS) + ' h'; }
    if (ms < 2 * SPAN_DAY_MS) { return '1 day'; }
    return Math.floor(ms / SPAN_DAY_MS) + ' days';
  }

  // A usage window named by its reported length, never by its provider (the
  // same vendor's windows differ by plan), then its vendor scope: "5 h",
  // "7 days - opus". Now and Accounts both name a window this way.
  function windowLabel(w) {
    var label = windowLengthText(Number(w.length_secs));
    return (w.scope === null || w.scope === undefined) ? label : label + ' - ' + w.scope;
  }

  function windowLengthText(secs) {
    if (!isFinite(secs) || secs <= 0) { return 'window of unknown length'; }
    var ms = secs * 1000;
    if (ms % SPAN_DAY_MS === 0) {
      var days = ms / SPAN_DAY_MS;
      return days + (days === 1 ? ' day' : ' days');
    }
    if (ms % SPAN_HOUR_MS === 0) { return (ms / SPAN_HOUR_MS) + ' h'; }
    if (ms % SPAN_MINUTE_MS === 0) { return (ms / SPAN_MINUTE_MS) + ' min'; }
    return secs + ' s';
  }

  // When a usage window resets, on the browser's own clock: the weekday and
  // the 24-hour time, as the busiest-hour tile writes an hour, then the span
  // to it. Six days or more ahead a weekday alone could name this week's day,
  // so the date joins it. A window that has not started has no reset yet,
  // whatever provisional instant it carries. Null when no reset is reported,
  // or when the reported one is not an instant a Date can hold.
  var RESET_WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
  var RESET_MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct',
    'Nov', 'Dec'];
  var DATED_DAYS = 6;
  var RESET_DATED_MS = DATED_DAYS * SPAN_DAY_MS;
  var UNKNOWN_TIME_TEXT = 'an unknown time';

  function windowResetText(started, resetAtMs, nowMs) {
    if (started === 'no') { return 'not started'; }
    if (resetAtMs === null || resetAtMs === undefined || !isClockInstant(Number(resetAtMs))) {
      return null;
    }
    var at = Number(resetAtMs);
    if (!isFinite(nowMs)) { return 'resets ' + resetClockText(at, true); }
    var left = at - nowMs;
    if (left <= 0) { return 'reset time passed'; }
    return 'resets ' + resetClockText(at, !(left < RESET_DATED_MS)) + ' (in ' + spanText(left) + ')';
  }

  function resetClockText(atMs, dated) {
    var d = new Date(atMs);
    var day = RESET_WEEKDAYS[d.getDay()];
    if (dated) { day += ' ' + d.getDate() + ' ' + RESET_MONTHS[d.getMonth()]; }
    return day + ' ' + hourMinute(d);
  }

  // An instant on the browser's clock as 24-hour HH:MM, led by the weekday
  // when it is not `nowMs`'s day, and by the date too from six calendar days
  // apart. Days are counted on the calendar, not in 24-hour spans, so a
  // daylight-saving change between the two cannot move the date rule. With
  // no usable `nowMs` the day cannot be judged, so the date is given.
  function clockText(atMs, nowMs) {
    if (!isClockInstant(atMs)) { return UNKNOWN_TIME_TEXT; }
    if (!isClockInstant(nowMs)) { return resetClockText(atMs, true); }
    var days = Math.abs(localDayNumber(new Date(atMs)) - localDayNumber(new Date(nowMs)));
    return days === 0 ? hourMinute(new Date(atMs)) : resetClockText(atMs, days >= DATED_DAYS);
  }

  // A finite number can still lie past the range a Date holds.
  function isClockInstant(ms) {
    return typeof ms === 'number' && !isNaN(new Date(ms).getTime());
  }

  function localDayNumber(d) {
    return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / SPAN_DAY_MS;
  }

  function hourMinute(d) { return twoDigits(d.getHours()) + ':' + twoDigits(d.getMinutes()); }

  function twoDigits(n) { return (n < 10 ? '0' : '') + n; }

  // The window's plain-language span, for a sentence that names it.
  var WINDOW_SPAN = {
    today: 'today',
    last24h: 'in the last 24 hours',
    week: 'this week',
    last7d: 'in the last 7 days',
    month: 'this month',
    all: 'all time'
  };

  // What each range covers, as its picker button's title. The calendar
  // ranges start at a local midnight; the trailing ranges are exact
  // durations ending now and never read the time zone.
  var WINDOW_COVERS = {
    today: 'since 00:00 local time',
    last24h: 'the 24 hours up to now',
    week: 'since Monday 00:00 local time',
    last7d: 'the 168 hours up to now',
    month: 'since the 1st at 00:00 local time',
    all: 'every request on record'
  };

  // ---- label maps ------------------------------------------------------

  // Humanized labels + hover tooltips for the value-domain wire tokens,
  // keyed by token FAMILY. The families here MIRROR the `.tok` CSS families
  // in dash_components.css (search "Value-domain tokens"): a new token is
  // added in BOTH adjacent, mutually-pointing places -- a color rule there, a
  // label entry here.
  //
  // Each entry is `{ label, title }`. `label` is the humanized VISIBLE text
  // (falls back to the raw token when omitted, so cramped wire tokens like
  // `five_hour` stay verbatim); `title` is the hover tooltip, which always
  // preserves the raw token or its meaning so nothing is lost. An unknown
  // token (or unknown family) passes through as its raw string with no
  // tooltip -- parity with the neutral `.tok` CSS fallback.
  var LABELS = {
    circuit: {
      closed: { label: 'OK', title: 'closed - healthy, requests flow' },
      open: { label: 'Open', title: 'open - failing fast, requests shed' },
      half_open_ready: { label: 'Half-open', title: 'half_open_ready - probing recovery' }
    },
    // Target eligibility reasons (the health panel's `eligibility.reason`).
    elig: {
      credential_unusable: { label: 'Credential unusable', title: 'credential_unusable - the seat cannot authenticate until it is fixed' },
      account_parked: { label: 'Account parked', title: 'account_parked - the account is resting after an upstream rejection' },
      breaker_open: { label: 'Circuit open', title: 'breaker_open - the circuit is open and failing fast' },
      breaker_retrying: { label: 'Retrying', title: 'breaker_retrying - the circuit is open; the next request retries it' },
      rate_limited: { label: 'Rate limited', title: 'rate_limited - the local request-rate limit has no capacity left' }
    },
    reach: {
      reachable: { label: 'Reachable', title: 'last dispatch outcome was ok' },
      degraded: { label: 'Degraded', title: 'last dispatch outcome was a failure family or gate refusal' },
      unknown: { label: 'Unknown', title: 'no settled outcome yet (fresh state or post-restart)' }
    },
    status: {
      Pass: { label: 'Pass', title: 'Pass' },
      Warn: { label: 'Warn', title: 'Warn' },
      Fail: { label: 'Fail', title: 'Fail' }
    },
    verdict: {
      'route-away': { label: 'Route away', title: 'route-away - capability filtered out for this target' },
      'force-supported': { label: 'Force supported', title: 'force-supported - capability forced on for this target' }
    },
    learned: {
      verified: { label: 'Verified', title: 'verified - capability confirmed supported for this target' },
      broken: { label: 'Broken', title: 'broken - capability confirmed unsupported for this target' }
    },
    prov: {
      override: { label: 'Override', title: 'override - a [capability.overrides.<spec>] entry' },
      learned: { label: 'Learned', title: 'learned - a non-expired acting negative in the learned registry' }
    },
    tier: {
      'self-identifying': { label: 'Self-identifying', title: 'the upstream declared the capability itself' },
      inferred: { label: 'Inferred', title: 'inferred from observed behavior' }
    },
    // Quota representative-claim. The raw token stays visible (no label
    // override for five_hour); the window meaning goes in the tooltip.
    claim: {
      five_hour: { title: 'five_hour - 5-hour rolling subscription window' },
      overage: { label: 'overage', title: 'overage - billing past the included subscription quota' }
    },
    // Quota STATUS / OVERAGE pass-through values (color families in CSS as
    // `.qstatus-*`). Tooltips are light; unknown values pass through raw.
    qstatus: {
      allowed: { title: 'within quota' },
      allowed_warning: { title: 'approaching the quota limit' },
      rejected: { title: 'quota exhausted, requests rejected' },
      queued: { title: 'requests queued behind the quota' },
      triggered: { title: 'overage billing engaged' }
    },
    // Provider auto-activation STATUS. `unknown` is an activation state this
    // build does not recognize, not an absence of one.
    actstatus: {
      activated: { label: 'Activated', title: 'a usable credential resolved for this provider' },
      unresolved: { label: 'Unresolved', title: 'no usable credential resolved - the reason is beside it' },
      unknown: { label: 'Unknown', title: 'an activation state this build does not recognize' }
    },
    // Provider auto-activation reason codes. Raw token stays visible where
    // space is tight; the meaning goes in the tooltip.
    activation: {
      oauth_missing: { title: 'oauth_missing - no OAuth credential on file' },
      oauth_expired: { title: 'oauth_expired - OAuth token expired, no refresh available' },
      oauth_store_unavailable: { title: 'oauth_store_unavailable - no OAuth store to probe (HOME or XDG absent)' },
      not_cataloged: { title: 'not_cataloged - no provider kind this build can configure uses this credential' },
      unknown: { title: 'unknown - an activation state this build does not recognize' }
    },
    // Health last-settled-outcome tokens.
    outcome: {
      ok: { label: 'ok' },
      rate_limited: { label: 'rate limited', title: 'rate_limited' },
      timeout: { label: 'timeout' },
      transport_error: { label: 'transport error', title: 'transport_error' },
      http_4xx: { label: 'http 4xx', title: 'http_4xx - a 4xx client-side rejection' },
      http_5xx: { label: 'http 5xx', title: 'http_5xx - a 5xx server-side failure' },
      circuit_open: { label: 'circuit open', title: 'circuit_open - derived from an open breaker' }
    },
    // Resolved failure-class names for the usage error breakdown.
    class: {
      'rate-limited': { label: 'rate limited' },
      auth: { label: 'auth' },
      'bad-request': { label: 'bad request' },
      'content-policy': { label: 'content policy' },
      'context-window': { label: 'context window' },
      'server-error': { label: 'server error' },
      timeout: { label: 'timeout' },
      'network-error': { label: 'network error' },
      overloaded: { label: 'overloaded' },
      'refused-reply': { label: 'refused reply', title: 'refused-reply - routectl could not accept what the provider sent' },
      'feature-unsupported': { label: 'feature unsupported' },
      unclassified: { label: 'unclassified', title: 'errors with no resolved failure class' }
    }
  };

  // Resolve a wire token to { label, title } for a family. Unknown token or
  // unknown family -> raw passthrough (label = raw, no tooltip), mirroring
  // the neutral `.tok` CSS fallback so nothing crashes or hides.
  function labelFor(family, raw) {
    var key = (raw === null || raw === undefined) ? '' : String(raw);
    var fam = LABELS[family];
    var entry = fam ? fam[key] : undefined;
    if (!entry) { return { label: key || '-', title: null }; }
    return { label: (entry.label === undefined) ? key : entry.label, title: entry.title || null };
  }

  // A humanized text cell (a plain value, or a titled span when the family
  // carries a tooltip) for tokens that are NOT `.tok` color pills: quota
  // claim, activation reasons, health last-outcomes, error-class names.
  // Returns a string when there is no tooltip (rendered via textContent) or
  // a titled span Node otherwise.
  function labelCell(family, raw) {
    var lab = labelFor(family, raw);
    if (!lab.title) { return lab.label; }
    var span = document.createElement('span');
    span.textContent = lab.label;
    span.title = lab.title;
    return span;
  }

