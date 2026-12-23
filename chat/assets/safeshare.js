(function () {
  if (window.__ss) return;
  var ATTRS = ['title', 'placeholder', 'aria-label', 'alt'];
  var texts = new Map(), attrs = new Map(), obs = null, holdTimer = null;
  var SCOPES = '.user-row,.agent-text,.thought,.tool-card,.mail-card,.gate,.branch-head,.chat-line,.dt-card,.dt-block,.pane-header,.rail-session,.open-row,.code-md,.code-readonly,[data-ss-scope]';
  var scopes = new WeakMap(), nextScope = 1;
  var curScope = -1;
  function scopeOf(el) {
    var c = el && el.closest ? el.closest(SCOPES) : null;
    if (!c) return -1;
    var id = scopes.get(c);
    if (!id) { id = nextScope++; scopes.set(c, id); }
    return id;
  }
  function maskOf(v) {
    return typeof window.__ssMask === 'function' ? window.__ssMask(v, curScope) : v;
  }
  function skip(el) { return !el || el.closest('script,style,textarea,[data-ss-real]'); }
  function text(n) {
    var v = n.nodeValue;
    if (!v || v.length < 2 || skip(n.parentElement)) return;
    var w = texts.get(n);
    if (w && w[1] === v) return;
    curScope = scopeOf(n.parentElement);
    var m = maskOf(v);
    if (m !== v) { texts.set(n, [v, m]); n.nodeValue = m; }
    else if (w) texts.delete(n);
  }
  function attr(el, a) {
    var v = el.getAttribute(a);
    var rec = attrs.get(el) || {};
    if (v === null) { if (rec[a]) { delete rec[a]; } return; }
    if (rec[a] && rec[a][1] === v) return;
    curScope = scopeOf(el);
    var m = maskOf(v);
    if (m !== v) { rec[a] = [v, m]; attrs.set(el, rec); el.setAttribute(a, m); }
    else if (rec[a]) delete rec[a];
  }
  function href(el) {
    var v = el.getAttribute('href');
    if (v === null || skip(el)) return;
    curScope = scopeOf(el);
    if (maskOf(v) !== v) {
      el.setAttribute('data-ss-href', v);
      el.removeAttribute('href');
      var rec = attrs.get(el) || {};
      rec.__href = true;
      attrs.set(el, rec);
    }
  }
  function element(el) {
    if (el.nodeType !== 1 || skip(el)) return;
    for (var i = 0; i < ATTRS.length; i++) if (el.hasAttribute(ATTRS[i])) attr(el, ATTRS[i]);
    if (el.tagName === 'A') href(el);
  }
  function walk(root) {
    if (root.nodeType === 3) { text(root); return; }
    if (root.nodeType !== 1 && root.nodeType !== 9 && root.nodeType !== 11) return;
    if (root.nodeType === 1) { if (skip(root)) return; element(root); }
    var tw = document.createTreeWalker(root, 5, null), n;
    while ((n = tw.nextNode())) { if (n.nodeType === 3) text(n); else element(n); }
  }
  function seen(list) {
    for (var i = 0; i < list.length; i++) {
      var r = list[i];
      if (r.type === 'characterData') text(r.target);
      else if (r.type === 'attributes') {
        if (r.attributeName === 'href') { if (r.target.tagName === 'A') href(r.target); }
        else attr(r.target, r.attributeName);
      } else {
        for (var j = 0; j < r.addedNodes.length; j++) walk(r.addedNodes[j]);
      }
    }
    if (texts.size > 20000) texts.forEach(function (_, n) { if (!n.isConnected) texts.delete(n); });
  }
  function restore() {
    texts.forEach(function (w, n) { if (n.nodeValue === w[1]) n.nodeValue = w[0]; });
    texts.clear();
    attrs.forEach(function (rec, el) {
      for (var a in rec) {
        if (a === '__href') {
          var h = el.getAttribute('data-ss-href');
          if (h !== null) { el.setAttribute('href', h); el.removeAttribute('data-ss-href'); }
        } else if (el.getAttribute(a) === rec[a][1]) {
          el.setAttribute(a, rec[a][0]);
        }
      }
    });
    attrs.clear();
  }
  window.__ss = {
    hold: function () {
      var h = document.documentElement;
      if (!h) return;
      h.classList.add('ss-hold');
      if (holdTimer !== null) clearTimeout(holdTimer);
      var off = function () { h.classList.remove('ss-hold'); holdTimer = null; };
      requestAnimationFrame(function () {
        requestAnimationFrame(function () {
          requestAnimationFrame(off);
        });
      });
      holdTimer = setTimeout(off, 400);
    },
    on: function () {
      if (obs) { obs.disconnect(); restore(); }
      walk(document.documentElement);
      obs = new MutationObserver(seen);
      obs.observe(document.documentElement, {
        subtree: true,
        childList: true,
        characterData: true,
        attributes: true,
        attributeFilter: ATTRS.concat(['href'])
      });
    },
    off: function () {
      if (obs) { obs.disconnect(); obs = null; }
      restore();
    }
  };
  if (window.__ssPendingHold) {
    window.__ssPendingHold = false;
    window.__ss.hold();
  }
  if (window.__ssPendingOn) {
    window.__ss.on();
  }
})();
