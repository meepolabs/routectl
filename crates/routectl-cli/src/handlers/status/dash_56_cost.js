  // ---- shared:cost -----------------------------------------------------

  // Every view draws a metric set's cost as ONE estimated dollar figure: the
  // sum of its credential sources' estimates, which hold every priced dollar
  // once. A figure with dollars from any source but a configured credential
  // carries a star that its view explains once (API_PRICE_NOTE). A source
  // names the credential a request was served with, never who paid for it, so
  // a figure with no star is still an estimate. Usage with no price is left
  // out of the figure, and the figure's hover names it.

  var API_PRICE_STAR = '*';
  var API_PRICE_NOTE = API_PRICE_STAR + ' at API prices';

  // The missing-price dimension the server names for cache writes of unknown
  // lifetime. No configuration key prices it at any rate; a page.rs test pins
  // it to the server's label.
  var UNKNOWN_LIFETIME_DIMENSION = 'cache write (unknown lifetime)';

  // The figure's dollars (null when nothing was priced) and whether it carries
  // the star. Every source counts, one this page has no name for included.
  function estimatedCost(m) {
    var usd = null;
    var isStarred = false;
    Object.keys(m.credential_sources).forEach(function (source) {
      var part = m.credential_sources[source].estimated_cost_usd;
      if (part === null) { return; }
      usd = (usd || 0) + part;
      if (part > 0 && source !== CONFIGURED_SOURCE) { isStarred = true; }
    });
    return { usd: usd, atApiPrices: isStarred };
  }

  // The figure as drawn: a faint dash for nothing, the star when it has one,
  // and what it leaves out as its title and as visually hidden text,
  // so the reason reaches a keyboard and a screen reader too. The hidden
  // text needs a positioned ancestor inside a scrolling table, or it widens
  // the page.
  function estimatedCostFigure(m) {
    var est = estimatedCost(m);
    var fig = dollarFigure(est.usd);
    fig.classList.add('cost-fig');
    if (est.atApiPrices) {
      var star = document.createElement('span');
      star.className = 'cost-star';
      star.setAttribute('aria-hidden', 'true');
      star.textContent = API_PRICE_STAR;
      fig.appendChild(star);
      fig.appendChild(srOnlyText(' ' + API_PRICE_NOTE.slice(API_PRICE_STAR.length + 1)));
    }
    var gap = leftOutText(m);
    if (gap) {
      fig.title = gap;
      fig.appendChild(srOnlyText(' (' + gap + ')'));
    }
    return fig;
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

  // Whether anything built under `root` carries the API-price star, so its
  // view draws the note that explains it.
  function hasApiPriceStar(root) {
    return !!root.querySelector('.cost-star');
  }

  // ---- end shared:cost -------------------------------------------------
