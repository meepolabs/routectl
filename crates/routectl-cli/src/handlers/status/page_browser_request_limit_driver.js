// ---- scenario: a request limit that keeps holding requests back ------------
//
// Test-only snippet injected after page_browser_model_load_driver.js, which
// serves `window.routectlModelLoad` as the attention list. The usage reads are
// answered from `window.routectlRequestLimitUsage`: `series` for the bucketed
// read behind Now's tiles, `model` for Traffic by model.
(function (d) {
  'use strict';

  var usage = window.routectlRequestLimitUsage;
  var inner = window.fetch;
  window.fetch = function (input, init) {
    var url = new URL(String(input), location.href);
    return inner(input, init).then(function (resp) {
      if (url.pathname !== '/status/query' || !init || typeof init.body !== 'string') {
        return resp;
      }
      var body = JSON.parse(init.body);
      var answer = body.bucket ? usage.series : usage[body.group_by];
      return answer ? new Response(JSON.stringify(answer), {
        status: 200,
        headers: { 'Content-Type': 'application/json' }
      }) : resp;
    });
  };

  function notSent(scope) {
    return d.shownText(document.querySelector(scope + ' .ended-line.neg'));
  }

  function trafficRows() {
    return Array.prototype.map.call(
      document.querySelectorAll('#traffic-groups tr.exp-row'), function (tr) {
        return {
          label: tr.querySelector('th').textContent,
          not_sent: d.shownText(tr.querySelector('.ended-line.neg'))
        };
      });
  }

  // Now beside the requests not sent, then Traffic through the item's link,
  // when it has one.
  d.scenario('request-limit-to-traffic', function () {
    return d.waitUntil('the count on Now and the top line', function () {
      return notSent('#body-now .kpi') && !document.getElementById('verdict-state').hidden;
    }).then(function () {
      var link = document.querySelector('#body-now .attn-item .attn-target');
      var top = document.querySelector('#verdict-link a');
      var out = {
        now_not_sent: notSent('#body-now .kpi'),
        verdict: document.getElementById('verdict-text').textContent,
        verdict_href: top ? top.getAttribute('href') : null,
        item_link: link ? link.textContent : null
      };
      if (!link) { return out; }
      link.click();
      return d.waitUntil('Traffic by model', function () {
        return trafficRows().length > 0 && !document.querySelector('#body-traffic .skeleton');
      }).then(function () {
        out.hash = location.hash;
        out.traffic = trafficRows();
        return out;
      });
    });
  });
})(window.routectlDriver);
