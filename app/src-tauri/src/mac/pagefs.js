// Page full screen inside the Iron window (mac/pagefs.rs, fullscreen.rs). WebKit's own element full
// screen is switched off for every tab, so this page-world script supplies the standard API. The
// element is put in the top layer (popover) and filled to the viewport; Rust makes the window itself
// full screen and answers each request. Rust refuses a request that is not after a real click or key.
(function () {
  var h = window.webkit && webkit.messageHandlers && webkit.messageHandlers.ironfs;
  if (!h || window.__ironFs) return;
  var el = null, pend = null, saved = null, ownPopover = false;
  var FILL = "position:fixed;inset:0;width:100vw;height:100vh;max-width:none;max-height:none;margin:0;padding:0;border:0;box-sizing:border-box;overflow:hidden;background:#000;transform:none;z-index:2147483647";
  function say(m) { try { h.postMessage(m); } catch (e) {} }
  function fire(target, type) { try { target.dispatchEvent(new Event(type, { bubbles: true, composed: true })); } catch (e) {} }
  // The element as the document sees it (a shadow tree's host, as the real API does).
  function visible() {
    var e = el;
    while (e && e.getRootNode && e.getRootNode() !== document && e.getRootNode().host) e = e.getRootNode().host;
    return e;
  }
  function put(e) {
    saved = e.getAttribute("style");
    e.style.cssText = (saved ? saved + ";" : "") + FILL.replace(/;/g, " !important;") + " !important";
    ownPopover = false;
    try {
      if (!e.hasAttribute("popover") && e.showPopover) { e.setAttribute("popover", "manual"); e.showPopover(); ownPopover = true; }
    } catch (x) { e.removeAttribute("popover"); }
  }
  function take(e) {
    try { if (ownPopover) { e.hidePopover(); e.removeAttribute("popover"); } } catch (x) {}
    if (saved === null) e.removeAttribute("style"); else e.setAttribute("style", saved);
    saved = null; ownPopover = false;
  }
  function changed(e) {
    fire(e, "fullscreenchange"); fire(e, "webkitfullscreenchange");
    if (!e.isConnected) { fire(document, "fullscreenchange"); fire(document, "webkitfullscreenchange"); }
  }
  function leave() {
    if (!el) return;
    var e = el;
    take(e);
    el = null;
    changed(e);
  }
  function request() {
    var e = this;
    if (!(e instanceof Element) || !e.isConnected) return Promise.reject(new TypeError("Element is not connected"));
    if (el === e) return Promise.resolve();
    if (pend) pend.rej(new TypeError("Superseded"));
    return new Promise(function (res, rej) { pend = { e: e, res: res, rej: rej }; say("enter"); });
  }
  // WebKit's own full screen stays on for child frames (embedded players), so the page's native getters
  // and exit call are kept for the case where one of them holds the full screen, not us.
  var D0 = Document.prototype, natExit = D0.exitFullscreen || D0.webkitExitFullscreen, nat = {};
  ["fullscreenElement", "webkitFullscreenElement", "webkitCurrentFullScreenElement", "webkitIsFullScreen"].forEach(function (n) {
    var d = Object.getOwnPropertyDescriptor(D0, n);
    nat[n] = d && d.get;
  });
  function exit() {
    if (!el) return natExit ? natExit.call(document) : Promise.resolve();
    leave();
    say("exit");
    return Promise.resolve();
  }
  var api = {
    // Rust's answer to "enter" (nonce = Rust's number for this request). Rust commits the window only
    // when this page confirms the same nonce with the element still connected.
    ack: function (nonce, ok) {
      var p = pend;
      if (!p) return;
      pend = null;
      if (!ok) { fire(p.e.isConnected ? p.e : document, "fullscreenerror"); p.rej(new TypeError("Fullscreen request denied")); return; }
      if (!p.e.isConnected) { say("abort:" + nonce); fire(document, "fullscreenerror"); p.rej(new TypeError("Element is not connected")); return; }
      if (el) leave();
      el = p.e;
      put(el);
      changed(el);
      say("confirm:" + nonce);
      p.res();
    },
    // Rust left full screen (Esc, tab switch, window exit).
    out: function () { if (pend) { pend.rej(new TypeError("Fullscreen request denied")); pend = null; } leave(); },
  };
  Object.defineProperty(window, "__ironFs", { value: api });
  function def(o, name, v) { try { Object.defineProperty(o, name, v); } catch (e) {} }
  var D = Document.prototype, E = Element.prototype;
  ["requestFullscreen", "webkitRequestFullscreen", "webkitRequestFullScreen"].forEach(function (n) { def(E, n, { value: request, configurable: true, writable: true }); });
  ["exitFullscreen", "webkitExitFullscreen", "webkitCancelFullScreen"].forEach(function (n) { def(D, n, { value: exit, configurable: true, writable: true }); });
  ["fullscreenElement", "webkitFullscreenElement", "webkitCurrentFullScreenElement"].forEach(function (n) { def(D, n, { get: function () { return el ? visible() : nat[n] ? nat[n].call(this) : null; }, configurable: true }); });
  ["fullscreenEnabled", "webkitFullscreenEnabled"].forEach(function (n) { def(D, n, { get: function () { return true; }, configurable: true }); });
  def(D, "webkitIsFullScreen", { get: function () { return el ? true : nat.webkitIsFullScreen ? nat.webkitIsFullScreen.call(this) : false; }, configurable: true });
  // A video's own full screen calls go the same way (the video element fills the window).
  if (window.HTMLVideoElement) {
    var V = HTMLVideoElement.prototype;
    ["webkitEnterFullscreen", "webkitEnterFullScreen"].forEach(function (n) { def(V, n, { value: request, configurable: true, writable: true }); });
    ["webkitExitFullscreen", "webkitExitFullScreen"].forEach(function (n) { def(V, n, { value: function () { exit(); }, configurable: true, writable: true }); });
    def(V, "webkitDisplayingFullscreen", { get: function () { return el === this; }, configurable: true });
  }
})();
