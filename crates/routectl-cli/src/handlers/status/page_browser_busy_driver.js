// A busy usage database: scenarios for page_browser_busy_tests.rs.
//
// A fetch layer over the driver's own turns the next `busyLeft` QUERY answers
// into busy ones and logs every QUERY with its page time. A mutation observer
// keeps every distinct state the watched section was in, each with the number
// of busy answers given by then, so a card that showed for one frame is seen
// and a test can count answers instead of reading a clock.
(function (d) {
  'use strict';

  var inner = window.fetch;
  // Longer than six reads on the page's slowest schedule take.
  var SPELL_LIMIT_MS = 200000;
  var busyLeft = 0;
  var busyAnswers = 0;
  var busyDelayMs = 0;
  var goodDelayMs = 0;
  var answers = 0;
  var queries = [];
  var states = [];
  var heldRound = null;
  var watched = null;

  var SECTIONS = {
    now: '#body-now [data-source="query_series"]',
    traffic: '#body-traffic [data-source="query"]'
  };

  function busyBody(text) {
    return JSON.stringify({
      schema_version: JSON.parse(text).schema_version, as_of: null, data: null, unavailable: 'db_busy'
    });
  }

  window.fetch = function (input, init) {
    if (!init || init.method !== 'QUERY') {
      return inner(input, init).then(function (resp) {
        var isHeld = heldRound && new URL(String(input), location.href).pathname === '/status';
        return isHeld ? heldRound(resp) : resp;
      });
    }
    var body = JSON.parse(init.body);
    queries.push({ window: body.window, bucketed: !!body.bucket, at: Date.now() });
    return inner(input, init).then(function (resp) {
      return resp.text().then(function (text) {
        answers += 1;
        if (busyLeft > 0) {
          busyLeft -= 1;
          return d.sleep(busyDelayMs).then(function () {
            busyAnswers += 1;
            return busyBody(text);
          });
        }
        return d.sleep(goodDelayMs).then(function () { return text; });
      }).then(function (text) {
        return new Response(text, { status: resp.status, headers: resp.headers });
      });
    });
  };

  function section() { return document.querySelector(SECTIONS[watched]); }

  // The section's text without its head's hint, which says when the figures
  // are stale and is not one of them.
  function figuresText(node) {
    var copy = node.cloneNode(true);
    copy.querySelectorAll('.card-hint').forEach(function (hint) { hint.remove(); });
    return copy.textContent;
  }

  function shown() {
    var node = section();
    if (!node || node.hidden) { return null; }
    var card = node.querySelector('.unavailable-msg');
    var isLoading = !!node.querySelector('.skeleton');
    return {
      stale: node.classList.contains('section--stale'),
      loading: isLoading,
      card: card ? card.textContent : null,
      card_title: card ? card.title : null,
      figures: (card || isLoading) ? null : figuresText(node)
    };
  }

  function record() {
    var now = shown();
    if (!now) { return; }
    var last = states[states.length - 1];
    if (last && JSON.stringify(last.shown) === JSON.stringify(now)) { return; }
    states.push({ shown: now, busy_answers: busyAnswers, at: Date.now() });
  }

  var observer = new MutationObserver(record);

  // Record `view`'s section from here on, starting with what it shows now.
  function watch(view) {
    watched = view;
    states = [];
    observer.disconnect();
    observer.observe(document.getElementById('body-' + view), {
      subtree: true, childList: true, characterData: true, attributes: true
    });
    record();
  }

  function figuresShown() {
    var now = shown();
    return !!now && now.figures !== null;
  }

  function cardShown() {
    var now = shown();
    return !!now && now.card !== null;
  }

  // The database turns free once the busy answers set are spent; wait for the
  // first good answer after them.
  function freed() {
    return d.waitUntil('the busy answers to be spent', function () { return busyLeft === 0; }, SPELL_LIMIT_MS)
      .then(function () {
        var target = answers + 1;
        return d.waitUntil('a good answer', function () {
          return answers >= target && figuresShown() && !shown().stale;
        }, SPELL_LIMIT_MS);
      });
  }

  function openWithFigures(view) {
    watched = view;
    return d.waitUntil('the first figures', figuresShown).then(function () { watch(view); });
  }

  Object.keys(SECTIONS).forEach(function (view) {
    [3, 6].forEach(function (count) {
      d.scenario('busy-' + count + '-' + view, function () {
        return openWithFigures(view).then(function () {
          busyLeft = count;
          return freed();
        }).then(function () { return { states: states }; });
      });
    });

    // Answers so slow that three of them span more than the limit, as the
    // timers of a page in the background do.
    d.scenario('busy-3-slow-' + view, function () {
      return openWithFigures(view).then(function () {
        busyDelayMs = 9000;
        busyLeft = 3;
        return freed();
      }).then(function () { return { states: states }; });
    });

    d.scenario('busy-first-load-' + view, function () {
      busyLeft = 6;
      watch(view);
      return freed().then(function () { return { states: states }; });
    });

    // Busy past the limit and through two reads after it, then free, then
    // one short collision more.
    d.scenario('busy-for-good-' + view, function () {
      var out = {};
      return openWithFigures(view).then(function () {
        out.queries_before = queries.length;
        busyLeft = Infinity;
        return d.waitUntil('the problem card', cardShown, 40000);
      }).then(function () {
        out.answers_at_card = busyAnswers;
        return d.waitUntil('two more busy answers', function () {
          return busyAnswers >= out.answers_at_card + 2;
        }, 60000);
      }).then(function () {
        out.busy_states = states.slice();
        out.busy_queries = queries.slice(out.queries_before);
        busyLeft = 0;
        return d.waitUntil('the figures to return', figuresShown, 60000);
      }).then(function () {
        watch(view);
        out.recovered = states.slice();
        busyLeft = 2;
        return freed();
      }).then(function () {
        out.later_states = states;
        return out;
      });
    });
  });

  // Six busy answers into Today's Traffic, `move` changes what the page asks
  // for; the database stays busy until the new view shows its card.
  function movedScenario(name, view, move) {
    d.scenario(name, function () {
      var out = {};
      return openWithFigures('traffic').then(function () {
        busyLeft = Infinity;
        return d.waitUntil('six busy answers', function () { return busyAnswers >= 6; }, SPELL_LIMIT_MS);
      }).then(function () {
        out.stale_before = shown().stale;
        var sent = queries.length;
        var given = busyAnswers;
        move();
        watch(view);
        return d.waitUntil('the problem card', cardShown, 40000).then(function () {
          out.states = states.map(function (s) {
            return { shown: s.shown, busy_answers: s.busy_answers - given, at: s.at };
          });
          out.queries = queries.slice(sent);
          return out;
        });
      });
    });
  }

  movedScenario('busy-range-moved', 'traffic', function () { d.pickWindow('week'); });
  movedScenario('busy-view-moved', 'now', function () { document.getElementById('tab-now').click(); });

  // Three busy answers on the first load, each slow enough that the page's 5 s
  // rounds are due a read again, and one aggregate round that lands, well or
  // failed, while the retry after the third is armed. The good answer is slow
  // too, so a read sent beside that retry is still out when the retry fires.
  ['lands', 'fails'].forEach(function (how) {
    d.scenario('busy-round-' + how, function () {
      var out = {};
      watch('traffic');
      busyDelayMs = 6000;
      goodDelayMs = 1000;
      busyLeft = 3;
      return d.waitUntil('the first read', function () { return queries.length === 1; }).then(function () {
        heldRound = function (resp) {
          return d.waitUntil('the third busy answer', function () { return busyAnswers === 3; }, SPELL_LIMIT_MS)
            .then(function () {
              heldRound = null;
              out.queries_at_round = queries.length;
              if (how === 'fails') { throw new TypeError('Failed to fetch'); }
              return resp;
            });
        };
        return d.waitUntil('the fourth read', function () { return queries.length >= 4; }, SPELL_LIMIT_MS);
      }).then(function () {
        return d.waitUntil('the figures', figuresShown, SPELL_LIMIT_MS);
      }).then(function () { return d.sleep(1000); }).then(function () {
        out.queries = queries.length;
        out.states = states;
        return out;
      });
    });
  });

  // The real server holds its ledger until it has refused `REFUSALS` reads,
  // and lets go while the page waits for its next one: that read is asked
  // again here until the server answers it, so the run depends on no timing
  // between the two.
  var REFUSALS = 6;

  d.scenario('busy-real-gate', function () {
    var refused = 0;
    var layered = window.fetch;
    window.fetch = function ask(input, init) {
      return layered(input, init).then(function (resp) {
        if (!init || init.method !== 'QUERY') { return resp; }
        return resp.clone().json().then(function (json) {
          if (json.unavailable !== 'db_busy') { return resp; }
          if (refused >= REFUSALS) { return ask(input, init); }
          refused += 1;
          return resp;
        });
      });
    };
    watch('traffic');
    return d.waitUntil('the section to fill', figuresShown, SPELL_LIMIT_MS).then(function () {
      return { refused: refused, states: states };
    });
  });
})(window.routectlDriver);
