  // ---- shared:cost -----------------------------------------------------

  // Every view draws a metric set's cost as ONE estimated dollar figure: the
  // sum of its credential sources' estimates, which hold every priced dollar
  // once. A source names the credential a request was served with, never who
  // paid for it, so every figure is an estimate, and the metric's name says so
  // wherever a view draws it. Usage with no price is left out of the figure,
  // and the figure's hover names it.

  var COST_LABEL = 'Estimated cost';
  var COST_METHOD = 'Estimated at API prices across all credential sources. Actual charges may differ.';

  // The missing-price dimension the server names for cache writes of unknown
  // lifetime. No configuration key prices it at any rate; a page.rs test pins
  // it to the server's label.
  var UNKNOWN_LIFETIME_DIMENSION = 'cache write (unknown lifetime)';

  // The figure's dollars, null when nothing was priced. Every source counts,
  // one this page has no name for included.
  function estimatedCost(m) {
    var usd = null;
    Object.keys(m.credential_sources).forEach(function (source) {
      var part = m.credential_sources[source].estimated_cost_usd;
      if (part !== null) { usd = (usd || 0) + part; }
    });
    return usd;
  }

  // The figure as drawn: a faint dash for nothing, and what it leaves out as
  // its title and as visually hidden text, so the reason reaches a keyboard
  // and a screen reader too. The hidden text needs a positioned ancestor
  // inside a scrolling table, or it widens the page.
  function estimatedCostFigure(m) {
    var fig = dollarFigure(estimatedCost(m));
    fig.classList.add('cost-fig');
    var gap = leftOutText(m);
    if (gap) {
      fig.title = gap;
      fig.appendChild(srOnlyText(' (' + gap + ')'));
    }
    return fig;
  }

  // The figure's visible word that it leaves something out, for a view with
  // no other place to say so: one word beside a dollar figure, another where
  // everything was left out; null when nothing is missing. What is missing
  // stays the figure's title and spoken text, so the word itself is not
  // spoken: draw it only beside an estimatedCostFigure of the same metrics.
  var PRICES_MISSING = 'some prices missing';
  var NO_PRICE = 'no price';

  function pricesMissingNote(m) {
    if (leftOutText(m) === null) { return null; }
    var note = attentionText('span', 'cost-missing', estimatedCost(m) === null ? NO_PRICE : PRICES_MISSING);
    note.setAttribute('aria-hidden', 'true');
    return note;
  }

  function dollarFigure(usd) {
    return figure(money(usd), null, usd === null ? null : '$');
  }

  // What the figure leaves out for want of a price, or null: written cache
  // tokens of unknown lifetime by count (the rest of their requests is in
  // the figure), and the models whose requests have no price at all.
  function leftOutText(m) {
    var unknown = num0(m.cache_write_unknown_tokens);
    var parts = [];
    if (unknown > 0) {
      parts.push(humanCount(unknown) +
        phrase(unknown, ' cache-write token', ' cache-write tokens') + ' of unknown lifetime');
    }
    var models = unpricedModels(m.missing_prices, unknown > 0);
    if (models.length) { parts.push(models.join(', ') + ' requests'); }
    return parts.length ? 'leaves out ' + parts.join(' and ') + ' (no price)' : null;
  }

  // The models a missing price leaves out, in the server's order, once each.
  // A missing unknown-lifetime price is already counted in tokens when any
  // were written; otherwise its requests have no price at all.
  function unpricedModels(prices, unknownCounted) {
    var models = [];
    prices.forEach(function (p) {
      if (unknownCounted && p.dimension === UNKNOWN_LIFETIME_DIMENSION) { return; }
      if (models.indexOf(p.model) < 0) { models.push(p.model); }
    });
    return models;
  }

  // ---- end shared:cost -------------------------------------------------
