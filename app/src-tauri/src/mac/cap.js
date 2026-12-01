// Iron's console and request recorder (CiC round 4). It runs in Iron's private world ("iron-bridge"),
// main frame only, and only in a tab where Claude asked for read_console_messages or
// read_network_requests (mac/channel.rs `cap_install`). Normal tabs never get it.
// Console messages and fetch/XMLHttpRequest requests come from mac/hook.js in the page's world as
// strings in DOM events named EV (the page can fake them: page data). Other requests (the document,
// scripts, styles, images, fonts, beacons) come from the browser's own resource timing, which the
// page cannot fake or hide: their address, kind, status, time and size, never a header or a body.
// The buffer here is bounded (1,000 entries and 256 KB of text per kind, oldest dropped and
// counted). Rust takes it with `__ironCap.take()` when a tool reads, and it comes as a message when
// the page goes away (pagehide), so a same-site page's entries are not lost. FROM_NOW: put into a
// page already loaded (the tool's first call), so older requests are not listed.
(function (EV, FROM_NOW) {
  // Started again on the same page (fix N4): the recorder here takes the new event name and starts
  // over from now (what it kept since the stop is dropped).
  if (window.__ironCap) { window.__ironCap.again(EV); return; }
  var MAXN = 1000, MAXB = 262144, L = [[], []], B = [0, 0], DROP = [0, 0];
  var since = FROM_NOW ? performance.now() : -1;
  function str(v, n) { return String(v == null ? "" : v).slice(0, n).toWellFormed(); }
  function push(k, e, size) {
    e.__s = size;
    L[k].push(e);
    B[k] += size;
    while (L[k].length > MAXN || B[k] > MAXB) {
      var o = L[k].shift();
      if (!o) break;
      B[k] -= o.__s;
      DROP[k]++;
    }
  }
  // Texts are kept to 6100 characters: Rust hides secret values (up to 4096 long) before it cuts at 2000.
  function con(a) {
    var e = { l: str(a[1], 12), t: str(a[2], 6100), s: str(a[3], 6100), n: Math.max(0, Math.min(1e9, a[4] | 0)) };
    push(0, e, e.l.length + e.t.length + e.s.length + 16);
  }
  function net(m, u, s, k, d, z) {
    var e = { m: str(m, 12), u: str(u, 6100), s: Math.max(0, Math.min(999, s | 0)), k: str(k, 16), d: Math.max(0, Math.round(+d || 0)), z: Math.max(0, z | 0) };
    push(1, e, e.m.length + e.u.length + e.k.length + 32);
  }
  function heard(ev) {
    var d = ev.detail, a;
    if (typeof d !== "string" || d.length > 65536) return;
    try { a = JSON.parse(d); } catch (e) { return; }
    if (!Array.isArray(a)) return;
    if (a[0] === "c") con(a);
    else if (a[0] === "n") net(a[1], a[2], a[3], a[4], a[5], 0);
  }
  document.addEventListener(EV, heard, true);
  function timing(en) {
    if (en.startTime < since) return;
    var k = String(en.initiatorType || "other");
    if (k === "fetch" || k === "xmlhttprequest") return; // the hook lists those, with their method
    net(k === "beacon" ? "POST" : "GET", en.name, en.responseStatus, en.entryType === "navigation" ? "document" : k, en.duration, en.transferSize);
  }
  try { new PerformanceObserver(function (l) { l.getEntries().forEach(timing); }).observe({ type: "resource", buffered: true }); } catch (e) {}
  try { new PerformanceObserver(function (l) { l.getEntries().forEach(timing); }).observe({ type: "navigation", buffered: true }); } catch (e) {}
  function take() {
    var clean = function (l) { return l.map(function (e) { var o = {}; for (var x in e) if (x !== "__s") o[x] = e[x]; return o; }); };
    var out = JSON.stringify({ c: clean(L[0]), n: clean(L[1]), dc: DROP[0], dn: DROP[1] });
    L = [[], []];
    B = [0, 0];
    DROP = [0, 0];
    return out;
  }
  function again(n) {
    document.removeEventListener(EV, heard, true);
    EV = String(n);
    document.addEventListener(EV, heard, true);
    since = performance.now();
    take();
  }
  Object.defineProperty(window, "__ironCap", { value: { take: take, again: again } });
  addEventListener("pagehide", function () {
    if (!L[0].length && !L[1].length && !DROP[0] && !DROP[1]) return;
    try { webkit.messageHandlers.iron.postMessage('{"kind":"cap","u":' + JSON.stringify(String(location.href)) + "," + take().slice(1)); } catch (e) {}
  }, true);
})
