// ---- scenarios: the verdict strip and the favicon ---------------------------
//
// Test-only snippet for page_browser_verdict_tests.rs, injected after
// page_browser_driver.js. A fetch layer over the driver's own: every rule set
// for a path applies in order, rewriting the answer's JSON, and any rule that
// fails it makes the answer fail the way an unreachable daemon does. A row a
// test supplies arrives as `window.routectlVerdictRow`, set by a snippet ahead
// of this one. Every wait is on a page state or an answer count, never on a
// span of time, so a slow machine only makes a run take longer.
(function (d) {
  'use strict';

  var inner = window.fetch;
  var rules = [];
  var answered = {};

  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    var picked = rules.map(function (rule) { return rule(url.pathname); })
      .filter(function (r) { return !!r; });
    return inner(input, init).then(function (resp) {
      return resp.text().then(function (text) {
        answered[url.pathname] = (answered[url.pathname] || 0) + 1;
        if (picked.some(function (r) { return r.fail; })) { throw new TypeError('Failed to fetch'); }
        var rewrites = picked.filter(function (r) { return r.rewrite; });
        var body = rewrites.length
          ? JSON.stringify(rewrites.reduce(function (json, r) { return r.rewrite(json); }, JSON.parse(text)))
          : text;
        return new Response(body, { status: resp.status, headers: resp.headers });
      });
    });
  };

  function answers(path) { return answered[path] || 0; }

  function nextAnswer(path, limitMs) {
    var target = answers(path) + 1;
    return d.waitUntil('the next ' + path + ' answer', function () {
      return answers(path) >= target;
    }, limitMs);
  }

  function onAggregate(rewrite) {
    return function (path) { return path === '/status' ? { rewrite: rewrite } : null; };
  }

  // The aggregate with `verdict` as the attention panel's verdict. The
  // envelope's as_of is what the strip's time is read from, so it is noted.
  var servedAsOf = null;
  function withVerdict(verdict) {
    return function (json) {
      var env = json.panels.attention;
      env.data.verdict = verdict;
      servedAsOf = env.as_of;
      return json;
    };
  }

  function faviconFill() {
    var href = document.getElementById('favicon').getAttribute('href');
    var m = /fill='%23([0-9a-f]{6})'/.exec(href);
    return m ? m[1] : href;
  }

  // The color token a computed color resolves to, read through a probe
  // painted with each candidate, or null for none of them.
  var TONES = ['ok', 'warn', 'neg', 'muted', 'fg'];
  function toneOf(color) {
    var probe = document.createElement('span');
    document.body.appendChild(probe);
    var found = TONES.filter(function (tone) {
      probe.style.color = 'var(--' + tone + ')';
      return getComputedStyle(probe).color === color;
    });
    document.body.removeChild(probe);
    return found.length ? found[0] : null;
  }

  // The state word as shown: null while it is hidden, else its text, its
  // color token and whether it is the first text of the spoken line.
  function stateWord() {
    var word = document.getElementById('verdict-state');
    if (word.hidden || getComputedStyle(word).display === 'none') {
      return { word: null, word_tone: null, word_first: null };
    }
    var said = word.parentNode.textContent.replace(/\s+/g, ' ').trim();
    return {
      word: word.textContent,
      word_tone: toneOf(getComputedStyle(word).color),
      word_first: said.indexOf(word.textContent + ' ') === 0 &&
        !!(word.compareDocumentPosition(document.getElementById('verdict-text')) &
          Node.DOCUMENT_POSITION_FOLLOWING)
    };
  }

  function strip() {
    var node = document.getElementById('verdict');
    var note = document.getElementById('verdict-note');
    var link = document.getElementById('verdict-link');
    var anchor = link.querySelector('a');
    var word = stateWord();
    return {
      word: word.word,
      word_tone: word.word_tone,
      word_first: word.word_first,
      text: document.getElementById('verdict-text').textContent,
      kind: ['ok', 'warn', 'bad', 'idle'].filter(function (k) {
        return node.classList.contains('verdict--' + k);
      }).join(','),
      dimmed: node.classList.contains('verdict--stale'),
      note: note.hidden ? null : note.textContent,
      link_children: link.childElementCount,
      link_text: anchor ? anchor.textContent : null,
      link_href: anchor ? anchor.getAttribute('href') : null,
      favicon: faviconFill(),
      slot: document.getElementById('range-slot').textContent
    };
  }

  // The time the strip should name for the served verdict: its 24-hour
  // hour and minute on this browser's clock.
  function servedTime() {
    var at = new Date(servedAsOf);
    var pad = function (n) { return (n < 10 ? '0' : '') + n; };
    return pad(at.getHours()) + ':' + pad(at.getMinutes());
  }

  // Every text the strip's sentence takes, in order, from the moment this is
  // called.
  function recordTexts() {
    var seen = [];
    var node = document.getElementById('verdict-text');
    new MutationObserver(function () { seen.push(node.textContent); })
      .observe(node, { childList: true, characterData: true, subtree: true });
    return seen;
  }

  // How long a held QUERY answer waits on the page's clock: long enough to
  // read the pane before it lands, short of the page's own QUERY timeout.
  var QUERY_HOLD_MS = 3000;

  function selectView(view) {
    var tab = document.getElementById('tab-' + view);
    if (tab.getAttribute('aria-selected') !== 'true') { tab.click(); }
  }

  // ---- a failing non-attention source leaves the verdict alone ------------

  // How a row breaks its source's answer: `unavailable` swaps the envelope
  // for a refusal, `invalid` keeps the data and adds a refusal (an envelope
  // that contradicts itself).
  function brokenEnvelope(env, mode) {
    if (mode === 'unavailable') {
      return { schema_version: env.schema_version, as_of: null, data: null, unavailable: 'db_unavailable' };
    }
    env.unavailable = 'db_unavailable';
    return env;
  }

  function ruleFor(row) {
    return function (path) {
      if (path !== row.path) { return null; }
      return {
        rewrite: function (json) {
          if (row.panel) {
            json.panels[row.panel] = brokenEnvelope(json.panels[row.panel], row.mode);
            return json;
          }
          return brokenEnvelope(json, row.mode);
        }
      };
    };
  }

  // The row's own evidence that its source really broke: the error card in
  // a section bound to that source.
  function controlShows(row) {
    return !!document.querySelector(row.card);
  }

  // One row on a fresh page: an ok verdict, the row's view open on its
  // source's first answer, then that source broken until it shows on the
  // source itself and one more aggregate round has landed.
  d.scenario('verdict-source-fails', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withVerdict(row.verdict)));
    var seen = {};
    return d.waitUntil('the served verdict', function () {
      return strip().text === row.verdict.text;
    }).then(function () {
      selectView(row.view);
      return nextAnswer(row.path, 30000);
    }).then(function () {
      seen.before = strip();
      seen.control_before = controlShows(row);
      rules.push(ruleFor(row));
      return d.waitUntil('the failure to show on its source', function () {
        return controlShows(row);
      }, 40000);
    }).then(function () {
      seen.control_after = true;
      return nextAnswer('/status', 30000);
    }).then(function () {
      seen.after = strip();
      return seen;
    });
  });

  // ---- before the first verdict -------------------------------------------

  d.scenario('verdict-before-first', function () {
    var held = true;
    d.hold(function (url) { return (held && url.pathname === '/status') ? 3000 : 0; });
    rules.push(onAggregate(withVerdict(window.routectlVerdictRow.verdict)));
    var out = {};
    return d.waitUntil('the start-up text', function () {
      return strip().text !== '';
    }).then(function () {
      out.held = strip();
      held = false;
      return d.waitUntil('the served verdict', function () {
        return strip().text === window.routectlVerdictRow.verdict.text;
      }, 30000);
    }).then(function () {
      out.answered = strip();
      return out;
    });
  });

  // ---- a verdict as served ------------------------------------------------

  d.scenario('verdict-live', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withVerdict(row.verdict)));
    return d.waitUntil('the served verdict', function () {
      return strip().text === row.verdict.text;
    }, 30000).then(function () {
      var out = strip();
      out.marked_up = document.getElementById('verdict').querySelectorAll('b, i, script, img').length;
      return out;
    });
  });

  // ---- an unchanged verdict leaves its live regions alone -----------------

  // Every change under the strip's two live regions (the state word and
  // sentence, and the note) from the moment this is called.
  function recordLiveRegionChanges() {
    var seen = [];
    var observer = new MutationObserver(function (records) {
      records.forEach(function (r) {
        seen.push({ type: r.type, target: r.target.id || r.target.nodeName, attribute: r.attributeName });
      });
    });
    var options = { childList: true, characterData: true, attributes: true, subtree: true };
    observer.observe(document.querySelector('.verdict-said'), options);
    observer.observe(document.getElementById('verdict-note'), options);
    return seen;
  }

  // A verdict lands; two more aggregate rounds serve it unchanged, then one
  // serves `row.changed`. The changes under the live regions are taken over
  // the unchanged rounds, then over the changed one.
  d.scenario('verdict-unchanged-rounds', function () {
    var row = window.routectlVerdictRow;
    var verdict = row.verdict;
    rules.push(onAggregate(function (json) { return withVerdict(verdict)(json); }));
    var out = {};
    var seen = null;
    return d.waitUntil('the served verdict', function () {
      return strip().text === row.verdict.text;
    }, 30000).then(function () {
      seen = recordLiveRegionChanges();
      out.rounds_before = answers('/status');
      return nextAnswer('/status', 30000);
    }).then(function () {
      return nextAnswer('/status', 30000);
    }).then(function () {
      out.rounds_after = answers('/status');
      out.unchanged = seen.splice(0);
      out.unchanged_strip = strip();
      verdict = row.changed;
      return d.waitUntil('the changed verdict', function () {
        return strip().text === row.changed.text;
      }, 30000);
    }).then(function () {
      out.changed = seen.splice(0);
      out.changed_strip = strip();
      return out;
    });
  });

  // ---- the last known verdict through an outage ---------------------------

  // A verdict lands; the daemon then fails `row.failures` aggregate rounds
  // in a row, observed after each; then it answers again with `row.after`.
  // Every sentence the strip takes from the first verdict on is recorded.
  d.scenario('verdict-outage', function () {
    var row = window.routectlVerdictRow;
    var verdict = row.verdict;
    rules.push(onAggregate(function (json) { return withVerdict(verdict)(json); }));
    var failing = false;
    rules.push(function (path) { return (failing && path === '/status') ? { fail: true } : null; });
    var out = { failed: [] };
    var texts = null;
    var step = d.waitUntil('the served verdict', function () {
      return strip().text === verdict.text;
    }, 30000).then(function () {
      texts = recordTexts();
      out.live = strip();
      out.served_time = servedTime();
      failing = true;
    });
    for (var i = 0; i < row.failures; i++) {
      step = step.then(function () {
        return nextAnswer('/status', 40000);
      }).then(function () {
        return d.waitUntil('the strip to mark the failure', function () {
          return strip().dimmed;
        });
      }).then(function () {
        out.failed.push(strip());
      });
    }
    return step.then(function () {
      verdict = row.after;
      failing = false;
      return d.waitUntil('the recovered verdict', function () {
        return strip().text === row.after.text;
      }, 45000);
    }).then(function () {
      out.recovered = strip();
      out.texts = texts;
      return out;
    });
  });

  // ---- a verdict the panel stops serving ----------------------------------

  // A verdict lands, then the attention panel answers with a refusal while
  // the daemon itself keeps answering.
  d.scenario('verdict-panel-unavailable', function () {
    var row = window.routectlVerdictRow;
    var refusing = false;
    rules.push(onAggregate(function (json) {
      if (!refusing) { return withVerdict(row.verdict)(json); }
      json.panels.attention = brokenEnvelope(json.panels.attention, 'unavailable');
      return json;
    }));
    var out = {};
    return d.waitUntil('the served verdict', function () {
      return strip().text === row.verdict.text;
    }, 30000).then(function () {
      out.served_time = servedTime();
      refusing = true;
      return d.waitUntil('the strip to mark the refusal', function () {
        return strip().dimmed;
      }, 30000);
    }).then(function () {
      out.refused = strip();
      return out;
    });
  });

  // ---- the target link ----------------------------------------------------

  // A verdict whose target names a view links to it; following the link
  // opens that view.
  d.scenario('verdict-link-opens', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withVerdict(row.verdict)));
    var out = {};
    return d.waitUntil('the verdict link', function () {
      return document.querySelector('#verdict-link a');
    }, 30000).then(function (link) {
      out.before = strip();
      link.click();
      return d.waitUntil('the linked view', function () {
        var tab = document.getElementById('tab-' + row.verdict.target);
        return tab.getAttribute('aria-selected') === 'true';
      });
    }).then(function () {
      out.hash = location.hash;
      out.pane_hidden = document.getElementById('pane-' + row.verdict.target).hidden;
      out.after = strip();
      out.focused = document.activeElement ? document.activeElement.id : null;
      return out;
    });
  });

  // The strip's link on each view the operator moves through, read in the
  // same task as the tab click, before any poll could repaint the strip.
  d.scenario('verdict-link-follows-view', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withVerdict(row.verdict)));
    var out = { views: [] };
    return d.waitUntil('the served verdict', function () {
      return strip().text === row.verdict.text;
    }, 30000).then(function () {
      out.start = strip();
      out.rounds_before = answers('/status');
      row.path.forEach(function (view) {
        document.getElementById('tab-' + view).click();
        var seen = strip();
        seen.view = view;
        out.views.push(seen);
      });
      out.rounds_after = answers('/status');
      return out;
    });
  });

  // ---- the request count only for the range it covers ---------------------

  d.scenario('range-slot-unanswered', function () {
    var holding = true;
    d.hold(function (url) { return (holding && url.pathname === '/status/query') ? 8000 : 0; });
    var out = {};
    return nextAnswer('/status', 30000).then(function () {
      return nextAnswer('/status', 30000);
    }).then(function () {
      out.unanswered = strip();
      holding = false;
      return d.waitUntil('a QUERY answer', function () {
        return /\d/.test(strip().slot);
      }, 45000);
    }).then(function () {
      out.answered = strip();
      return out;
    });
  });

  // ---- tab badges ---------------------------------------------------------

  // Every tab badge as shown: its text, its tone and whether it is dimmed,
  // keyed by view. A hidden badge reads as null.
  function badges() {
    var out = {};
    Array.prototype.forEach.call(document.querySelectorAll('.tab-badge'), function (node) {
      var view = node.id.replace(/^badge-/, '');
      out[view] = node.hidden ? null : {
        text: node.textContent,
        kind: ['warn', 'error', 'muted'].filter(function (k) {
          return node.classList.contains('tab-badge--' + k);
        }).join(','),
        dimmed: node.classList.contains('tab-badge--dimmed')
      };
    });
    return out;
  }

  // The aggregate with the row's attention counts and a doctor report of
  // `row.doctor_warn` Warn findings, so the old doctor-derived count differs
  // from the attention one.
  function withCounts(row) {
    return function (json) {
      json.panels.attention.data.counts = row.counts;
      var findings = [];
      for (var i = 0; i < row.doctor_warn; i++) {
        findings.push({ section: 'config', name: 'warn ' + i, status: 'Warn', detail: 'warn ' + i, remediation: null });
      }
      json.panels.doctor.data.report.findings = findings;
      return json;
    };
  }

  d.scenario('badges-counts', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withCounts(row)));
    return nextAnswer('/status', 30000).then(function () {
      return nextAnswer('/status', 30000);
    }).then(function () {
      return {
        badges: badges(),
        doctor_findings: document.querySelectorAll('#body-doctor .docfinding').length
      };
    });
  });

  // Badges with figures in them, then `row.failures` aggregate rounds that
  // fail the way an unreachable daemon's do, observed after each, then a
  // round that answers again.
  d.scenario('badges-outage', function () {
    var row = window.routectlVerdictRow;
    rules.push(onAggregate(withCounts(row)));
    var failing = false;
    rules.push(function (path) { return (failing && path === '/status') ? { fail: true } : null; });
    var holdingQuery = true;
    d.hold(function (url) {
      return (holdingQuery && url.pathname === '/status/query') ? QUERY_HOLD_MS : 0;
    });
    var out = { failed: [] };
    var step = nextAnswer('/status', 30000).then(function () {
      return nextAnswer('/status', 30000);
    }).then(function () {
      out.live = badges();
      failing = true;
    });
    for (var i = 0; i < row.failures; i++) {
      step = step.then(function () {
        return nextAnswer('/status', 40000);
      }).then(function () {
        return d.waitUntil('the strip to mark the failure', function () {
          return strip().dimmed;
        });
      }).then(function () {
        out.failed.push(badges());
      });
    }
    return step.then(function () {
      failing = false;
      return d.waitUntil('the recovered strip', function () {
        return !strip().dimmed;
      }, 45000);
    }).then(function () {
      out.recovered = badges();
      selectView('traffic');
      return d.waitUntil('the Traffic view', function () {
        return !!document.querySelector('#body-traffic .skeleton, #body-traffic .unavailable-msg');
      });
    }).then(function () {
      out.traffic_opened = {
        loading: !!document.querySelector('#body-traffic .skeleton'),
        failed: !!document.querySelector('#body-traffic .unavailable-msg')
      };
      holdingQuery = false;
      return out;
    });
  });

  // ---- a query source left behind through outages --------------------------

  var TRAFFIC_SECTION = '#body-traffic [data-source="query"]';

  // Traffic's query section as its pane shows it.
  function trafficSection() {
    var section = document.querySelector(TRAFFIC_SECTION);
    var status = document.getElementById('status-traffic');
    return {
      present: !!section,
      stale: !!section && section.classList.contains('section--stale'),
      status: status ? status.textContent : null
    };
  }

  // Traffic is opened and answered once, then left for Now. The aggregate
  // fails and recovers twice while Traffic is away. After each recovery
  // Traffic is opened with its own QUERY held, so the pane shows what the
  // page kept for it before that answer lands; after the first the page
  // goes back to Now before the held answer arrives, after the second the
  // answer is let land.
  d.scenario('badges-outage-revisit', function () {
    var failing = false;
    var holdingQuery = false;
    rules.push(function (path) { return (failing && path === '/status') ? { fail: true } : null; });
    d.hold(function (url) {
      return (holdingQuery && url.pathname === '/status/query') ? QUERY_HOLD_MS : 0;
    });
    var out = { cycles: [] };

    function openTraffic() {
      selectView('traffic');
      return d.waitUntil('the Traffic query section', function () {
        return trafficSection().present;
      });
    }

    function outageAndRecovery() {
      var cycle = {};
      failing = true;
      return nextAnswer('/status', 40000).then(function () {
        return d.waitUntil('the strip to mark the failure', function () { return strip().dimmed; });
      }).then(function () {
        cycle.during = { traffic_badge: badges().traffic };
        failing = false;
        return d.waitUntil('the recovered strip', function () { return !strip().dimmed; }, 45000);
      }).then(function () {
        holdingQuery = true;
        cycle.query_answers = answers('/status/query');
        return openTraffic();
      }).then(function () {
        cycle.revisit = trafficSection();
        cycle.revisit.traffic_badge = badges().traffic;
        out.cycles.push(cycle);
        return cycle;
      });
    }

    var step = nextAnswer('/status', 30000).then(function () {
      selectView('traffic');
      return nextAnswer('/status/query', 30000);
    }).then(function () {
      return d.waitUntil('Traffic answered', function () {
        var seen = trafficSection();
        return seen.present && !seen.stale;
      });
    }).then(function () {
      out.answered = trafficSection();
      selectView('now');
      return d.waitUntil('the Now view', function () {
        return document.getElementById('tab-now').getAttribute('aria-selected') === 'true';
      });
    }).then(outageAndRecovery).then(function () {
      holdingQuery = false;
      selectView('now');
      return d.waitUntil('the Now view', function () {
        return document.getElementById('tab-now').getAttribute('aria-selected') === 'true';
      });
    }).then(outageAndRecovery).then(function (last) {
      return d.waitUntil('Traffic cleared by its own query', function () {
        return !trafficSection().stale && answers('/status/query') > last.query_answers;
      }, 30000);
    }).then(function () {
      holdingQuery = false;
      out.cleared = trafficSection();
      return out;
    });
    return step;
  });
})(window.routectlDriver);
