// ---- scenarios: the Now needs-attention section ---------------------------
//
// Test-only snippet injected after page_browser_driver.js. The attention
// panel arrives in the /status aggregate; each scenario rewrites that panel
// per answer (n = answers for /status before this one) and reads the section
// the page drew from it.
(function (d) {
  'use strict';

  var SECTION = '#body-now [data-source="attention"]';

  // The raw-token prefix of the fixture's logged-out seat, the item whose fix
  // command the selection scenario selects.
  var FIX_ITEM_TOKEN = 'credential_unusable';

  function section() {
    var node = document.querySelector(SECTION);
    if (!node) { throw new Error('no attention section on Now'); }
    return node;
  }

  function rows() {
    return Array.prototype.slice.call(section().querySelectorAll('.attn-item'));
  }

  // An active item's raw token: its cause line's title.
  function rawOf(row) {
    var cause = row.querySelector('.attn-cause');
    return cause && cause.title ? cause.title : null;
  }

  function rowWithToken(prefix) {
    var found = rows().filter(function (row) {
      var raw = rawOf(row);
      return raw !== null && raw.indexOf(prefix) === 0;
    });
    if (found.length !== 1) { throw new Error(found.length + ' rows carry ' + prefix); }
    return found[0];
  }

  function textIn(row, selector) {
    var node = row.querySelector(selector);
    return node ? node.textContent : null;
  }

  function rewriteAttention(edit) {
    d.rewrite(function (url, text, n) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      edit(agg.panels.attention, n);
      return JSON.stringify(agg);
    });
  }

  function itemWithToken(panel, prefix) {
    return panel.data.items.filter(function (item) {
      return item.raw_token.indexOf(prefix) === 0;
    })[0];
  }

  function waitForRows() {
    return d.waitUntil('the attention items', function () {
      var node = document.querySelector(SECTION);
      return node && node.querySelectorAll('.attn-item').length > 0;
    });
  }

  // The selected item's fix and a sibling's cause both change on every
  // answer: the sibling shows the section repainted, the selected fix shows
  // what the server sent and the held item does not.
  d.scenario('now-fix-selection', function () {
    var served = { fix: null };
    rewriteAttention(function (panel, n) {
      var fixed = itemWithToken(panel, FIX_ITEM_TOKEN);
      fixed.fix = fixed.fix + ' # round ' + n;
      served.fix = fixed.fix;
      panel.data.items[0].cause = panel.data.items[0].cause + ' (round ' + n + ')';
    });
    return waitForRows().then(function () {
      var code = rowWithToken(FIX_ITEM_TOKEN).querySelector('.attn-fix-code');
      var node = code.firstChild;
      var range = document.createRange();
      range.setStart(node, 0);
      range.setEnd(node, node.nodeValue.length);
      var sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
      var picked = sel.toString();
      return d.acrossRounds('/status', 2, function () {
        var now = window.getSelection();
        return {
          picked: picked,
          same_text: picked !== '' && now.toString() === picked,
          same_anchor: now.anchorNode === node,
          connected: node.isConnected,
          shown_fix: textIn(rowWithToken(FIX_ITEM_TOKEN), '.attn-fix-code'),
          served_fix: served.fix,
          figure: textIn(rows()[0], '.attn-cause')
        };
      }).then(function (out) {
        window.getSelection().removeAllRanges();
        return d.waitFor('/status', 1).then(function () {
          var live = rowWithToken(FIX_ITEM_TOKEN).querySelector('.attn-fix-code');
          out.released = { shown_fix: live.textContent, served_fix: served.fix };
          live.focus();
          out.focus = {
            tag: live.tagName.toLowerCase(),
            tab_index: live.tabIndex,
            focused: document.activeElement === live
          };
          return out;
        });
      });
    });
  });

  // Ctrl+A pressed on the focused fix command, and on the focused pane
  // itself, which carries no command.
  d.scenario('now-fix-select-all', function () {
    return waitForRows().then(function () {
      var row = rowWithToken(FIX_ITEM_TOKEN);
      var fix = row.querySelector('.attn-fix-code');
      return {
        fix_text: fix.textContent,
        fix: d.pressSelectAll(fix),
        pane: d.pressSelectAll(document.getElementById('pane-now')),
        user_select: getComputedStyle(fix).userSelect
      };
    });
  });

  // A color as the page computes it for `value` (a token reference).
  function resolvedColor(value) {
    var probe = document.createElement('span');
    probe.style.color = value;
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    document.body.removeChild(probe);
    return color;
  }

  function rowObservation(row) {
    var link = row.querySelector('.attn-target');
    return {
      class_name: row.className,
      severity: textIn(row, '.attn-sev'),
      subject: textIn(row, '.attn-subject'),
      cause: textIn(row, '.attn-cause'),
      recovered: textIn(row, '.attn-recovered'),
      raw: rawOf(row),
      fix: textIn(row, '.attn-fix-code'),
      remediation: textIn(row, '.attn-remediation-text'),
      code_in_remediation: row.querySelectorAll('.attn-remediation code').length,
      href: link ? link.getAttribute('href') : null,
      link_text: link ? link.textContent : null,
      cause_color: getComputedStyle(row.querySelector('.attn-cause')).color
    };
  }

  // What one drawn item is, read as a sighted reader and as a screen reader
  // meet it: its form, its shown text and accessible name, every code
  // element in it, its height, and its color.
  function itemForm(row) {
    return {
      id: row.id,
      class_name: row.className,
      shown: row.innerText,
      name: d.accessibleName(row),
      codes: Array.prototype.map.call(row.querySelectorAll('code'), function (c) {
        return c.textContent;
      }),
      fix: textIn(row, '.attn-fix-code'),
      raw: rawOf(row),
      visible: d.shownText(row),
      raw_hidden: Array.prototype.map.call(row.querySelectorAll('.raw-token'), function (n) {
        return { text: n.textContent, hidden: n.getBoundingClientRect().width <= 1 };
      }),
      height: row.getBoundingClientRect().height,
      font_size: getComputedStyle(row).fontSize,
      border_top: getComputedStyle(row).borderTopWidth,
      border_left: getComputedStyle(row).borderLeftWidth,
      color: getComputedStyle(row).color
    };
  }

  // The attention section's lines in order, the all-clear line among them,
  // and the vertical space between each line and the one before it, read
  // from layout offsets: an item's entrance transform does not count.
  function sectionForm() {
    var lists = section().querySelectorAll('.attn-list');
    var lines = lists.length
      ? Array.prototype.slice.call(lists[0].children)
      : Array.prototype.slice.call(section().querySelectorAll('.attn-clear'));
    var gaps = [];
    for (var i = 1; i < lines.length; i++) {
      gaps.push(lines[i].offsetTop - (lines[i - 1].offsetTop + lines[i - 1].offsetHeight));
    }
    return {
      lists: lists.length,
      list_border: lists.length ? getComputedStyle(lists[0]).borderTopWidth : null,
      lines: lines.map(function (n) {
        if (n.classList.contains('attn-clear')) { return 'clear'; }
        return Array.prototype.filter.call(n.classList, function (c) { return c !== 'attn-enter'; }).join(' ');
      }),
      gaps: gaps,
      clear: textIn(section(), '.attn-clear'),
      clear_font_size: section().querySelector('.attn-clear')
        ? getComputedStyle(section().querySelector('.attn-clear')).fontSize : null,
      items: rows().map(itemForm),
      faint: resolvedColor('var(--faint)')
    };
  }

  // The active item with the fix command the selection scenarios use, and
  // the same condition on another subject served recovered 12 minutes ago:
  // the recovered one still carries the fix and raw token the daemon sent,
  // so a line that drew them would show it.
  function formItems(panel) {
    var active = itemWithToken(panel, FIX_ITEM_TOKEN);
    if (!active || !active.fix) { throw new Error('the fixture lacks an active item with a fix'); }
    active.severity = 'degraded';
    var recovered = JSON.parse(JSON.stringify(active));
    recovered.key = active.key + '-earlier';
    recovered.subject = active.subject + ' (earlier)';
    recovered.state = 'recovered';
    recovered.recovered_at_ms = Date.parse(panel.as_of) - 12 * 60000;
    return { recovered: recovered, active: active };
  }

  function servedCase(panel, which) {
    var picked = formItems(panel);
    var items = {
      zero: [],
      recovered: [picked.recovered],
      mixed: [picked.active, picked.recovered]
    }[which];
    panel.data.items = items;
    panel.data.counts.broken = 0;
    panel.data.counts.degraded = which === 'mixed' ? 1 : 0;
    panel.data.counts.recovered = which === 'zero' ? 0 : 1;
    panel.data.counts.doctor_fail = 0;
    return items;
  }

  // The section as drawn from three answers in turn: nothing listed, one
  // recovered item alone, then one active item with one recovered item. The
  // served items of each case are reported beside what was drawn.
  d.scenario('now-attention-forms', function () {
    var current = { which: 'zero', served: null };
    rewriteAttention(function (panel) {
      current.served = servedCase(panel, current.which);
    });
    var out = {};
    var step = d.waitUntil('the attention section', function () {
      return document.querySelector(SECTION + ' .attn-clear');
    });
    ['zero', 'recovered', 'mixed'].forEach(function (which) {
      step = step.then(function () {
        current.which = which;
        return d.waitFor('/status', 1);
      }).then(function () {
        out[which] = sectionForm();
        out[which].served = current.served;
      });
    });
    return step.then(function () { return out; });
  });

  // The section as the fixture serves it, every item active or recovered.
  d.scenario('now-attention-rows', function () {
    return waitForRows().then(sectionForm);
  });

  // One item served active, then the same item served recovered: the node
  // the list drew it in, its form before and after, where the section head
  // sits, and how many entrances the item runs, so a form change that
  // replaced the item's node (an exit and a fresh entrance) shows.
  d.scenario('now-attention-recovers-in-place', function () {
    var current = { recovered: false };
    rewriteAttention(function (panel) {
      var picked = formItems(panel);
      var item = picked.active;
      if (current.recovered) {
        item.state = 'recovered';
        item.recovered_at_ms = Date.parse(panel.as_of) - 3 * 60000;
      }
      panel.data.items = [item];
    });
    function observe(row) {
      var head = section().querySelector('.card-head, h2');
      return {
        same_node: row === document.getElementById(row.id),
        connected: row.isConnected,
        form: itemForm(document.getElementById(row.id)),
        row_top: document.getElementById(row.id).getBoundingClientRect().top,
        head_top: head ? head.getBoundingClientRect().top : null,
        entrance: entranceOf(document.getElementById(row.id))
      };
    }
    // How many entrance animations the item runs now: one while a node new
    // to the list slides in, none once it has, and none on a node the list
    // kept.
    function entranceOf(node) {
      return node.getAnimations().filter(function (a) { return a.animationName === 'attnenter'; }).length;
    }
    // The pane's entrance slides it up by a few pixels. Headless Chrome under
    // a virtual-time budget may render no frame of it before the first
    // reading, so the entrance is ended here rather than awaited; the item's
    // own entrance is left running, since the scenario compares it.
    function endPaneEntrance() {
      section().closest('.pane').getAnimations().forEach(function (a) { a.finish(); });
    }
    var drawn = null;
    return d.waitUntil('the active item', function () {
      if (!document.querySelector(SECTION)) { return null; }
      var r = rows();
      if (r.length !== 1) { return null; }
      if (!drawn) { drawn = { node: r[0], entrance: entranceOf(r[0]) }; }
      return r[0].querySelector('.attn-fix-code') ? r[0] : null;
    }).then(function (row) {
      endPaneEntrance();
      var out = { drawn_entrance: drawn.node === row ? drawn.entrance : null, before: observe(row) };
      current.recovered = true;
      return d.waitUntil('the item recovered', function () {
        var now = document.getElementById(row.id);
        return now && now.classList.contains('attn-item--recovered');
      }).then(function () {
        out.after = observe(row);
        return out;
      });
    });
  });

  // The order the Now view stacks its sections in, by the source each one
  // reads, and the top of each once every one has drawn.
  d.scenario('now-section-order', function () {
    return d.waitUntil('every Now section drawn', function () {
      var body = document.getElementById('body-now');
      return body.querySelector('.kpi') && body.querySelector('.glance-pool') &&
        body.querySelector('.attn-item');
    }).then(function () {
      var stack = document.getElementById('body-now').querySelector('.tabstack');
      var sections = Array.prototype.filter.call(stack.children, function (n) {
        return n.hasAttribute('data-source');
      });
      return {
        sources: sections.map(function (n) { return n.getAttribute('data-source'); }),
        tops: sections.map(function (n) { return n.getBoundingClientRect().top; }),
        providers_in: sections.map(function (n) { return n.querySelectorAll('.provcard').length; }),
        kpis_in: sections.map(function (n) { return n.querySelectorAll('.kpi').length; }),
        glance_in: sections.map(function (n) { return n.querySelectorAll('.glance-pool').length; })
      };
    });
  });

  // Every row as drawn, the section's count strip, the section text, and the
  // grey a recovered row is drawn in. The envelope's as_of moves 7 minutes
  // past the fixture's recovery instant.
  d.scenario('now-attention-list', function () {
    rewriteAttention(function (panel) {
      panel.as_of = new Date(Date.parse(panel.as_of) + 7 * 60000).toISOString();
    });
    return waitForRows().then(function () {
      return d.waitFor('/status', 1);
    }).then(function () {
      var counts = Array.prototype.map.call(
        section().querySelectorAll('.attn-count'),
        function (n) { return n.textContent; });
      return {
        rows: rows().map(rowObservation),
        counts: counts,
        body_text: document.getElementById('body-now').textContent,
        faint: resolvedColor('var(--faint)'),
        fg: resolvedColor('var(--fg)')
      };
    }).then(function (out) {
      var link = rows()[0].querySelector('.attn-target');
      out.clicked_href = link.getAttribute('href');
      link.click();
      return d.waitUntil('the linked view', function () {
        return location.hash === out.clicked_href;
      }).then(function () {
        out.after_click = {
          hash: location.hash,
          pane_shown: !document.getElementById('pane-' + out.clicked_href.slice(1)).hidden
        };
        return out;
      });
    });
  });

  // ---- one needs-attention tally on Now and Doctor --------------------------

  // A section's head as drawn: the name its text reads as, its title, each
  // tally part with its severity, figure, text and colors, the row words,
  // and whether the tally sits on the title's line, after it.
  function tallyOf(sectionNode) {
    var title = sectionNode.querySelector('.card-head');
    var parts = Array.prototype.map.call(title.querySelectorAll('.attn-count'), function (n) {
      return {
        severity: n.getAttribute('data-severity'),
        figure: textIn(n, '.attn-count-n'),
        text: n.textContent,
        color: getComputedStyle(n).color,
        background: getComputedStyle(n).backgroundColor
      };
    });
    var h = title.querySelector('.card-title').getBoundingClientRect();
    var tally = title.querySelector('.attn-counts');
    var t = tally ? tally.getBoundingClientRect() : null;
    return {
      name: d.accessibleName(title),
      title: textIn(title, '.card-title'),
      parts: parts,
      words: Array.prototype.map.call(sectionNode.querySelectorAll('.attn-sev'), function (n) {
        return n.textContent;
      }),
      active_rows: sectionNode.querySelectorAll('.attn-item:not(.attn-item--recovered)').length,
      tally_beside_title: !t || t.width === 0 ||
        (t.left >= h.right - 1 && Math.abs(t.top - h.top) <= 2 && Math.abs(t.bottom - h.bottom) <= 2)
    };
  }

  // The fixture's items with every active one served at `severities[i % n]`
  // and the counts made to match; `clear` serves nothing at all.
  function servedSeverities(panel, severities) {
    var counts = { broken: 0, degraded: 0 };
    var i = 0;
    panel.data.items.forEach(function (item) {
      if (item.state === 'recovered') { return; }
      item.severity = severities[i % severities.length];
      if (item.severity in counts) { counts[item.severity] += 1; }
      i += 1;
    });
    if (!severities.length) {
      panel.data.items = [];
      panel.data.counts.recovered = 0;
    }
    panel.data.counts.broken = counts.broken;
    panel.data.counts.degraded = counts.degraded;
  }

  var TALLY_CASES = {
    one: ['degraded'],
    mixed: ['broken', 'degraded', 'degraded'],
    unknown: ['critical'],
    clear: []
  };

  // The Now and Doctor heads and rows over four answers in turn: every
  // active item degraded, a mix of broken and degraded, every one at a
  // severity the page has no word for, then nothing.
  d.scenario('now-attention-tally', function () {
    var current = { which: 'one' };
    rewriteAttention(function (panel) { servedSeverities(panel, TALLY_CASES[current.which]); });
    var out = { warn: resolvedColor('var(--warn)'), neg: resolvedColor('var(--neg)'),
      faint: resolvedColor('var(--faint)') };
    var doctor = '#body-doctor [data-source="attention"]';
    var step = d.waitUntil('the attention items', function () {
      return document.querySelector(SECTION + ' .attn-item');
    }).then(function () {
      document.getElementById('tab-doctor').click();
      return d.waitUntil('the Doctor list', function () { return document.querySelector(doctor + ' .card-head'); });
    });
    Object.keys(TALLY_CASES).forEach(function (which) {
      step = step.then(function () {
        current.which = which;
        return d.waitFor('/status', 2);
      }).then(function () {
        document.getElementById('tab-now').click();
        return d.sleep(100);
      }).then(function () {
        var now = tallyOf(section());
        document.getElementById('tab-doctor').click();
        return d.sleep(100).then(function () {
          out[which] = { now: now, doctor: tallyOf(document.querySelector(doctor)) };
        });
      });
    });
    return step.then(function () { return out; });
  });

  // The empty ledger's card on Now: where its title and text start against
  // the card's own box, and the card padding every other card keeps.
  d.scenario('now-empty-aligned', function () {
    return d.waitUntil('the empty card', function () {
      return document.querySelector('#body-now .card.empty .empty-title');
    }).then(function () {
      var card = document.querySelector('#body-now .card.empty');
      var cs = getComputedStyle(card);
      var probe = document.createElement('div');
      probe.className = 'card';
      document.getElementById('body-now').appendChild(probe);
      var padding = parseFloat(getComputedStyle(probe).paddingLeft);
      probe.remove();
      var box = card.getBoundingClientRect();
      var contentLeft = box.left + parseFloat(cs.borderLeftWidth) + padding;
      function lefts(selector) {
        return Array.prototype.map.call(card.querySelectorAll(selector), function (n) {
          return n.getBoundingClientRect().left - contentLeft;
        });
      }
      return {
        title: textIn(card, '.empty-title'),
        card_width: box.width,
        inner_width: card.querySelector('.empty-inner').getBoundingClientRect().width,
        offsets: lefts('.empty-title, .empty-body')
      };
    });
  });

  // Daemon strings that look like markup are drawn as text.
  d.scenario('now-attention-markup', function () {
    var markup = '<b>bold</b> & <img src=x>';
    rewriteAttention(function (panel) {
      panel.data.items[0].cause = markup;
      panel.data.items[0].subject = markup;
      panel.data.items[0].raw_token = markup;
    });
    return waitForRows().then(function () {
      var row = rows()[0];
      return {
        markup: markup,
        cause: textIn(row, '.attn-cause'),
        subject: textIn(row, '.attn-subject'),
        raw: rawOf(row),
        b_elements: document.querySelectorAll('#body-now b').length,
        img_elements: document.querySelectorAll('#body-now img').length
      };
    });
  });

  // The attention panel answers unavailable inside an otherwise good
  // aggregate: its section shows the error card and the traffic tiles still
  // render beside it.
  d.scenario('now-attention-unavailable', function () {
    rewriteAttention(function (panel) {
      panel.unavailable = 'attention_failed';
      panel.data = null;
    });
    return d.waitUntil('the Now tiles and the attention card', function () {
      var body = document.getElementById('body-now');
      return body.querySelectorAll('.kpi').length > 0 &&
        !!body.querySelector('[data-source="attention"] .unavailable-msg');
    }).then(function () {
      var body = document.getElementById('body-now');
      var cards = body.querySelectorAll('.unavailable-msg, .incompatible-msg');
      return {
        error_cards: cards.length,
        cards_in_attention: section().querySelectorAll('.unavailable-msg').length,
        card_text: cards.length ? cards[0].textContent : null,
        attention_title: textIn(section(), '.card-title'),
        attention_rows: section().querySelectorAll('.attn-item').length,
        kpis: body.querySelectorAll('.kpi').length,
        providers: body.querySelectorAll('.provcard').length
      };
    });
  });
})(window.routectlDriver);

// ---- scenarios: accounts at a glance ---------------------------------------
//
// The accounts panel arrives in the /status aggregate too. Each scenario
// reads the glance section the page drew from it, rewriting the panel per
// answer where it needs a reading the fixture does not carry.
(function (d) {
  'use strict';

  var GLANCE = '#body-now [data-source="accounts"]';

  function glance() {
    var node = document.querySelector(GLANCE);
    if (!node) { throw new Error('no accounts section on Now'); }
    return node;
  }

  function rewriteAccounts(edit) {
    d.rewrite(function (url, text, n) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      edit(agg.panels.accounts.data.accounts, n);
      return JSON.stringify(agg);
    });
  }

  function accountRow(rows, account) {
    var found = rows.filter(function (r) { return r.account === account; });
    if (found.length !== 1) { throw new Error(found.length + ' rows for ' + account); }
    return found[0];
  }

  function waitForGlance() {
    return d.waitUntil('the accounts glance', function () {
      var node = document.querySelector(GLANCE);
      return node && node.querySelectorAll('.glance-seat').length > 0;
    });
  }

  function resolvedBackground(value) {
    var probe = document.createElement('span');
    probe.style.backgroundColor = value;
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).backgroundColor;
    document.body.removeChild(probe);
    return color;
  }

  function resolvedColor(value) {
    var probe = document.createElement('span');
    probe.style.color = value;
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    document.body.removeChild(probe);
    return color;
  }

  function textOrNull(node) {
    return node ? node.textContent : null;
  }

  function meterObservation(meter) {
    var fill = meter.querySelector('.meter-fill');
    return {
      class_name: meter.className,
      label: meter.querySelector('.meter-label').textContent,
      pct: meter.querySelector('.meter-pct').textContent,
      word: textOrNull(meter.querySelector('.meter-word')),
      reset: textOrNull(meter.querySelector('.meter-reset')),
      age: textOrNull(meter.querySelector('.glance-meter-age')),
      shown: d.shownText(meter),
      title: meter.title,
      name: d.accessibleName(meter),
      fill: getComputedStyle(fill).backgroundColor,
      opacity: getComputedStyle(meter).opacity,
      fill_opacity: getComputedStyle(fill).opacity,
      pct_color: getComputedStyle(meter.querySelector('.meter-pct')).color
    };
  }

  function seatObservation(seat) {
    var noReading = seat.querySelector('.glance-noreading');
    return {
      account: seat.getAttribute('data-account'),
      name: seat.querySelector('.glance-seat-name').textContent,
      login: seat.querySelector('.glance-login').className,
      login_text: seat.querySelector('.glance-login-text').textContent,
      login_shown: d.shownText(seat.querySelector('.glance-login')),
      no_reading: noReading ? noReading.textContent : null,
      bars: seat.querySelectorAll('.meter-bar').length,
      meters: Array.prototype.map.call(seat.querySelectorAll('.meter'), meterObservation)
    };
  }

  function poolsDrawn() {
    return Array.prototype.map.call(glance().querySelectorAll('.glance-pool'), function (pool) {
      return {
        id: pool.id,
        name: pool.querySelector('.glance-pool-name').textContent,
        seats: Array.prototype.map.call(pool.querySelectorAll('.glance-seat'), seatObservation)
      };
    });
  }

  function palette() {
    return {
      meter: resolvedBackground('var(--meter)'),
      meter_warn: resolvedBackground('var(--meter-warn)'),
      meter_full: resolvedBackground('var(--meter-full)'),
      muted: resolvedColor('var(--muted)')
    };
  }

  // The glance exactly as the fixture panel serves it, plus the accounts
  // the panel lists, so the test can tell which were left off.
  d.scenario('now-glance-as-served', function () {
    var served = { accounts: null };
    rewriteAccounts(function (rows) { served.accounts = rows; });
    return waitForGlance().then(function () {
      var link = glance().querySelector('.glance-link');
      return {
        pools: poolsDrawn(),
        served: served.accounts,
        link_href: link ? link.getAttribute('href') : null,
        palette: palette()
      };
    });
  });

  // The labelled seat's two windows nearly used and at its limit; Codex as
  // an account the meter has never read (no window, no report), in no pool.
  d.scenario('now-glance-levels', function () {
    rewriteAccounts(function (rows) {
      var seat = accountRow(rows, 'anthropic#a');
      seat.windows[0].used = 0.95;
      seat.windows[0].remaining = 0.05;
      seat.windows[1].used = 1;
      seat.windows[1].stale = false;
      seat.windows[1].remaining = 0;
      var codex = accountRow(rows, 'codex');
      codex.credential = { state: 'usable' };
      codex.report = 'no_reading';
      codex.windows = [];
      codex.last_accepted = null;
      codex.pools = [];
    });
    return waitForGlance().then(function () {
      return d.waitFor('/status', 1);
    }).then(function () {
      return { pools: poolsDrawn(), palette: palette() };
    });
  });

  // Against the panel's clock: the labelled seat's 5 h window resets in
  // 4 h 10 min and its stale weekly in 8 days; the Codex login reports one
  // window not started, carrying the provisional reset an unstarted window
  // has.
  d.scenario('now-glance-resets', function () {
    var served = {};
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var now = Date.parse(agg.panels.accounts.as_of);
      served.as_of_ms = now;
      var rows = agg.panels.accounts.data.accounts;
      var seat = accountRow(rows, 'anthropic#a');
      seat.windows[0].reset_at_ms = now + 250 * 60000;
      seat.windows[1].reset_at_ms = now + 8 * 24 * 3600000;
      var codex = accountRow(rows, 'codex');
      codex.report = 'windows';
      codex.windows = [JSON.parse(JSON.stringify(seat.windows[0]))];
      codex.windows[0].used = 0;
      codex.windows[0].started = 'no';
      codex.windows[0].reset_at_ms = now + 5 * 3600000;
      return JSON.stringify(agg);
    });
    return waitForGlance().then(function () {
      return { as_of_ms: served.as_of_ms, pools: poolsDrawn() };
    });
  });

  // The labelled seat's first window arrives with its used fraction null:
  // the payload no longer matches its shape.
  d.scenario('now-glance-window-unread', function () {
    rewriteAccounts(function (rows) {
      accountRow(rows, 'anthropic#a').windows[0].used = null;
    });
    return d.waitUntil('the glance section drawn and the Now tiles', function () {
      var body = document.getElementById('body-now');
      var node = document.querySelector(GLANCE);
      var drawn = node && (node.querySelector('.unavailable-msg') || node.querySelector('.glance-seat'));
      return drawn && body.querySelectorAll('.kpi').length > 0;
    }).then(function () {
      var body = document.getElementById('body-now');
      var card = glance().querySelector('.unavailable-msg');
      return {
        card_text: card ? card.textContent : null,
        meters: Array.prototype.map.call(glance().querySelectorAll('.meter-pct'), function (n) {
          return n.textContent;
        }),
        attention_rows: body.querySelectorAll('[data-source="attention"] .attn-item').length,
        kpis: body.querySelectorAll('.kpi').length
      };
    });
  });

  // The first window's use moves on every answer: the bar is the same node,
  // its width follows the reading, and the width change is animated.
  d.scenario('now-glance-meter-moves', function () {
    rewriteAccounts(function (rows, n) {
      accountRow(rows, 'anthropic#a').windows[0].used = 0.2 + n * 0.05;
    });
    var selector = '.glance-seat[data-account="anthropic#a"] .meter-fill';
    return waitForGlance().then(function () {
      var fill = glance().querySelector(selector);
      return d.acrossRounds('/status', 2, function () {
        var live = glance().querySelector(selector);
        return {
          same_node: live === fill,
          connected: fill.isConnected,
          pct: live.style.getPropertyValue('--pct').trim(),
          transition: getComputedStyle(live).transitionProperty,
          figure: live.parentNode.parentNode.querySelector('.meter-pct').textContent
        };
      });
    });
  });
})(window.routectlDriver);

// ---- scenarios: a login's word and color on Now and on Accounts ------------
//
// Subscription accounts cloned from the Codex row, one per entry of
// `window.routectlLoginRows` ([{account, state, pools}]), read off Now's
// glance and then off the Accounts table.
(function (d) {
  'use strict';

  function rewriteLogins() {
    d.rewrite(function (url, text) {
      if (url.pathname !== '/status') { return text; }
      var agg = JSON.parse(text);
      var data = agg.panels.accounts.data;
      var base = data.accounts.filter(function (r) { return r.account === 'codex'; })[0];
      data.accounts = window.routectlLoginRows.map(function (want) {
        var row = JSON.parse(JSON.stringify(base));
        row.account = want.account;
        row.provider_entry = want.account;
        row.login_label = null;
        row.pools = want.pools;
        row.credential = {
          state: want.state, cause: null, since_ms: null, until_ms: null, fix: null, remediation: null
        };
        return row;
      });
      return JSON.stringify(agg);
    });
  }

  function dotColor(node) { return getComputedStyle(node).backgroundColor; }

  d.scenario('now-login-words', function () {
    rewriteLogins();
    var out = { dark: matchMedia('(prefers-color-scheme: dark)').matches, now: {}, accounts: {} };
    return d.waitUntil('the glance seats', function () {
      return document.querySelectorAll('#body-now .glance-seat').length;
    }).then(function () {
      Array.prototype.forEach.call(document.querySelectorAll('#body-now .glance-seat'), function (seat) {
        var login = seat.querySelector('.glance-login');
        out.now[seat.getAttribute('data-account')] = {
          word: login.textContent, shown: d.shownText(login),
          dot: dotColor(seat.querySelector('.glance-login-dot'))
        };
      });
      document.getElementById('tab-accounts').click();
      return d.waitUntil('the account rows', function () {
        return document.querySelectorAll('#body-accounts .acct-seat').length;
      });
    }).then(function () {
      Array.prototype.forEach.call(document.querySelectorAll('#body-accounts .acct-seat'), function (seat) {
        out.accounts[seat.querySelector('.acct-name').title] = {
          word: seat.querySelector('.acct-login').textContent,
          dot: dotColor(seat.querySelector('.acct-state-dot'))
        };
      });
      return out;
    });
  });

  // What Now and Accounts say of the seat's reading, shown and spoken.
  d.scenario('now-reading-words', function () {
    function seen(node) {
      return { meters: node.querySelectorAll('.meter').length, shown: d.shownText(node), spoken: d.accessibleName(node) };
    }
    var out = {};
    return d.waitForElement('body-now').then(function () {
      return d.waitUntil('the glance seat', function () {
        return document.querySelector('#body-now .glance-seat');
      });
    }).then(function (seat) {
      out.now = seen(seat);
      document.getElementById('tab-accounts').click();
      return d.waitUntil('the account row', function () {
        return document.querySelector('#body-accounts .acct-seat');
      });
    }).then(function (seat) {
      out.accounts = seen(seat);
      return out;
    });
  });
})(window.routectlDriver);
