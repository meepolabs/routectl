// ---- scenarios: a model that could not load, on Now and Doctor -------------
//
// Test-only snippet injected after page_browser_driver.js. The attention list
// a test built arrives as `window.routectlModelLoad`, set by a snippet ahead
// of this one, and replaces that panel's data in every /status answer.
(function (d) {
  'use strict';

  var SLACK_PX = 1;

  d.rewrite(function (url, text) {
    if (url.pathname !== '/status') { return text; }
    var agg = JSON.parse(text);
    agg.panels.attention.data = window.routectlModelLoad;
    return JSON.stringify(agg);
  });

  function view() { return location.hash.slice(1).split('?')[0]; }

  function rows() {
    return Array.prototype.slice.call(
      document.querySelectorAll('#body-' + view() + ' .attn-item'));
  }

  function waitForRows() {
    var expected = window.routectlModelLoad.items.length;
    return d.waitUntil('every item drawn', function () {
      return rows().length === expected && !document.getElementById('verdict-state').hidden;
    });
  }

  function textIn(row, selector) {
    var node = row.querySelector(selector);
    return node ? node.textContent : null;
  }

  // Whether `node`, or anything in it, cuts text off or runs past the right
  // edge of `box`.
  function spills(node, box) {
    var right = box.getBoundingClientRect().right;
    return [node].concat(Array.prototype.slice.call(node.querySelectorAll('*')))
      .some(function (n) {
        return n.getBoundingClientRect().right > right + SLACK_PX ||
          (getComputedStyle(n).overflowX !== 'visible' && n.scrollWidth > n.clientWidth + SLACK_PX);
      });
  }

  function itemOf(row) {
    var link = row.querySelector('.attn-target');
    return {
      class_name: row.className,
      subject: textIn(row, '.attn-subject'),
      cause: textIn(row, '.attn-cause'),
      fix: textIn(row, '.attn-fix-code'),
      remediation: textIn(row, '.attn-remediation-text'),
      href: link ? link.getAttribute('href') : null,
      link_text: link ? link.textContent : null,
      spills: spills(row, row)
    };
  }

  function colorOf(value) {
    var probe = document.createElement('span');
    probe.style.color = value;
    document.body.appendChild(probe);
    var color = getComputedStyle(probe).color;
    document.body.removeChild(probe);
    return color;
  }

  d.scenario('model-load-items', function () {
    return waitForRows().then(function () {
      var root = document.documentElement;
      var strip = document.getElementById('verdict');
      var word = document.getElementById('verdict-state');
      var link = document.querySelector('#verdict-link a');
      var badge = document.getElementById('badge-doctor');
      return {
        view: view(),
        inner_width: window.innerWidth,
        root_font_px: parseFloat(getComputedStyle(root).fontSize),
        page_scrolls_sideways: root.scrollWidth > root.clientWidth,
        items: rows().map(itemOf),
        badge: badge.hidden ? null : badge.textContent,
        warn: colorOf('var(--warn)'),
        verdict: {
          word: word.textContent,
          word_color: getComputedStyle(word).color,
          is_warn: strip.classList.contains('verdict--warn'),
          text: document.getElementById('verdict-text').textContent,
          href: link ? link.getAttribute('href') : null,
          spills: spills(strip, strip)
        }
      };
    });
  });

  d.scenario('model-load-link', function () {
    return waitForRows().then(function () {
      rows()[0].querySelector('.attn-target').click();
      return d.waitUntil('Accounts opened', function () {
        return view() === 'accounts' && !document.getElementById('pane-accounts').hidden;
      });
    }).then(function () { return { hash: location.hash }; });
  });
})(window.routectlDriver);
