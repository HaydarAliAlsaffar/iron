// Iron's private-world script (mac/channel.rs). It runs in a WKContentWorld the page cannot see or
// change, and only when Rust runs it: on YouTube pages (the stall watchdog, MODE "watch") and when
// the user asks for the page text (MODE "text"). Normal pages never run it. NAV is the page's
// navigation number from Rust. Reports are JSON strings posted to the handler; the text is the
// return value, which only Rust (the caller) receives.
(function (NAV, MODE) {
  if (MODE === "text") {
    // A bounded walk, not innerText (which would build the whole text of a huge page first): text
    // nodes in document order, skipping script, style, hidden and similar subtrees, until 30,000
    // characters or 50,000 visited nodes, whichever comes first.
    var MAX = 30000, BUDGET = 50000, seen = 0, out = "", STOP = {};
    // A textarea's text is its default value (a field's contents), so it is skipped like an input's.
    var SKIP = { script: 1, style: 1, noscript: 1, template: 1, svg: 1, iframe: 1, object: 1, head: 1, textarea: 1 };
    var BLOCK = { p: 1, div: 1, li: 1, tr: 1, br: 1, h1: 1, h2: 1, h3: 1, h4: 1, h5: 1, h6: 1, section: 1, article: 1, blockquote: 1, pre: 1, table: 1, ul: 1, ol: 1 };
    var root = document.body || document.documentElement;
    if (!root) return "";
    var tw = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
      acceptNode: function (n) {
        // Counted here, so rejected subtrees (and long runs of hidden siblings) use the budget too.
        if (++seen > BUDGET) throw STOP;
        if (n.nodeType !== 1) return NodeFilter.FILTER_ACCEPT;
        return SKIP[n.localName] || n.hidden || n.getAttribute("aria-hidden") === "true" ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
      },
    });
    try {
      for (var n = tw.nextNode(); n && out.length < MAX; n = tw.nextNode()) {
        if (n.nodeType === 3) out += n.data.slice(0, MAX - out.length).replace(/\s+/g, " ");
        else if (BLOCK[n.localName]) out += "\n";
      }
    } catch (e) {
      if (e !== STOP) throw e;
    }
    // Control characters (except tab and newline) become spaces, broken surrogates U+FFFD.
    return out.slice(0, MAX).replace(/[\u0000-\u0008\u000b-\u001f\u007f]/g, " ").toWellFormed();
  }
  var h = window.webkit && webkit.messageHandlers && webkit.messageHandlers.iron;
  if (!h) return "no handler";
  function post(m) {
    m.nav = NAV;
    h.postMessage(JSON.stringify(m));
  }
  if (MODE !== "watch") return "bad mode";
  // Stall watchdog: a playing video whose time has not moved for 8 s is reported once per video.
  // It polls (1 s) only on /watch pages; elsewhere it waits for YouTube's own navigation event.
  // A page restored from the back-forward cache keeps its old copy, so a new copy stops the old timer.
  var old = window.__ironWatch;
  if (old && old.timer) clearInterval(old.timer);
  var w = (window.__ironWatch = { timer: 0, id: "", last: -1, since: 0, sent: {} });
  w.tick = function () {
    if (location.pathname !== "/watch") return w.check();
    var id = new URLSearchParams(location.search).get("v") || "";
    var v = document.querySelector("video");
    if (id !== w.id) w.id = id, w.last = -1;
    if (!v || v.paused || v.ended || w.sent[id] || !/^[A-Za-z0-9_-]{1,64}$/.test(id)) return (w.last = -1);
    var now = Date.now();
    if (v.currentTime !== w.last) return (w.last = v.currentTime), (w.since = now);
    if (now - w.since >= 8000) {
      w.sent[id] = 1;
      post({ kind: "stall", video: id, time: v.currentTime });
    }
  };
  w.check = function () {
    var on = location.pathname === "/watch";
    if (on && !w.timer) w.timer = setInterval(w.tick, 1000);
    if (!on && w.timer) clearInterval(w.timer), (w.timer = 0);
  };
  if (!old) {
    // Fake events from the page only make it look at location again.
    document.addEventListener("yt-navigate-finish", function () { window.__ironWatch.check(); });
    addEventListener("popstate", function () { window.__ironWatch.check(); });
  }
  w.check();
  return "watching";
})
