// Iron's console and request hook, page side (CiC round 4). It runs in the PAGE's own world, main
// frame only, and only in a tab where Claude asked for read_console_messages or
// read_network_requests (mac/channel.rs `cap_install`). Normal tabs never get it.
// It hands each console message (console.log, info, warn, error, debug, trace, an uncaught error, an
// unhandled rejection) and each fetch or XMLHttpRequest (method, address, status, time: never a
// header, a cookie or a body) to Iron's private world (mac/cap.js) as a string in a DOM event named
// EV. The page can see this hook and can send fake events: everything it hands over is page data.
// EV is the event name of this recorder start (fix N4); G is Iron's mark name for this app run.
(function (G, EV) {
  // Once per page (fix L10): a recorder started again after a Stop finds this page already hooked
  // and only hands the hook the new event name. A non-enumerable, read-only window property named
  // G, so the page cannot list or clear it (it can call it: what it hands over is page data anyway).
  try {
    var had = Object.getOwnPropertyDescriptor(window, G);
    if (had) { had.value(EV); return; }
    Object.defineProperty(window, G, { value: function (n) { EV = String(n); } });
  } catch (e) { return; }
  var D = EventTarget.prototype.dispatchEvent, CE = window.CustomEvent, doc = document, P = performance, S = String, J = JSON.stringify;
  var busy = 0;
  function send(a) {
    try { D.call(doc, new CE(EV, { detail: J(a) })); } catch (e) {}
  }
  // One value as short text: objects two levels deep, 20 keys. Strings are not cut here (a cut could
  // halve a secret before Iron hides it); the whole message is, at 6100 characters.
  function one(v, d) {
    try {
      if (v === null || v === undefined || (typeof v !== "object" && typeof v !== "function")) return S(v);
      if (typeof v === "function") return "function " + (v.name || "");
      if (v instanceof Error) return v.name + ": " + v.message;
      if (typeof Node === "function" && v instanceof Node) return "<" + S(v.nodeName).toLowerCase() + ">";
      var arr = Array.isArray(v);
      if (d > 1) return arr ? "[…]" : "{…}";
      var ks = Object.keys(v), out = [];
      for (var i = 0; i < ks.length && i < 20; i++) {
        var x = v[ks[i]];
        out.push((arr ? "" : ks[i] + ": ") + (typeof x === "string" ? J(x.slice(0, 6100)) : one(x, d + 1)));
      }
      if (ks.length > 20) out.push("…");
      return arr ? "[" + out.join(", ") + "]" : "{" + out.join(", ") + "}";
    } catch (e) {
      return "?";
    }
  }
  function text(args) {
    var out = "";
    for (var i = 0; i < args.length && out.length < 6100; i++) out += (i ? " " : "") + one(args[i], 0);
    return out.slice(0, 6100);
  }
  ["log", "info", "warn", "error", "debug", "trace"].forEach(function (k) {
    var f = console[k];
    if (typeof f !== "function") return;
    console[k] = function () {
      if (!busy) {
        busy++;
        try { send(["c", k, text(arguments)]); } catch (e) {}
        busy--;
      }
      return f.apply(this, arguments);
    };
  });
  addEventListener("error", function (e) {
    // "Script error." with no file is WebKit's word for an error it hides, and is also what Iron's own
    // first try of a script that does not compile leaves behind (agent_dev.rs `candidates`): left out.
    if (e instanceof ErrorEvent && !(e.message === "Script error." && !e.filename)) send(["c", "exception", S(e.message).slice(0, 6100), S(e.filename || "").slice(0, 6100), e.lineno | 0]);
  }, true);
  addEventListener("unhandledrejection", function (e) { send(["c", "exception", "Unhandled rejection: " + one(e.reason, 0)]); }, true);
  function abs(u) {
    try { return new URL(S(u), location.href).href; } catch (e) { return ""; }
  }
  var F = window.fetch;
  if (typeof F === "function") {
    window.fetch = function (input, init) {
      var m = "GET", u = "";
      try {
        m = S((init && init.method) || (input && typeof input === "object" && input.method) || "GET").toUpperCase();
        u = abs(input && typeof input === "object" && "url" in input ? input.url : input);
      } catch (e) {}
      var t = P.now(), p = F.apply(this, arguments);
      try {
        p.then(function (r) { send(["n", m, u, r.status | 0, "fetch", P.now() - t]); }, function () { send(["n", m, u, 0, "fetch", P.now() - t]); });
      } catch (e) {}
      return p;
    };
  }
  var X = window.XMLHttpRequest && XMLHttpRequest.prototype;
  if (X) {
    var open = X.open, sendX = X.send, info = new WeakMap();
    X.open = function (m, u) {
      try { info.set(this, [S(m).toUpperCase(), abs(u)]); } catch (e) {}
      return open.apply(this, arguments);
    };
    X.send = function () {
      var x = this, i = info.get(x), t = P.now();
      if (i) try { x.addEventListener("loadend", function () { send(["n", i[0], i[1], x.status | 0, "xhr", P.now() - t]); }); } catch (e) {}
      return sendX.apply(this, arguments);
    };
  }
})
